//! Mute or unmute game windows from Windows itself: each program's audio session has its own
//! mute switch (the one in the Volume Mixer). The game's own volume settings are not touched.
//!
//! Core Audio through raw COM calls (no extra crates): every audio output device, every session
//! on it, matched by the session's process (its identifier string ends in the exe's path).

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

type HRESULT = i32;
type Obj = *mut c_void;

#[repr(C)]
struct GUID(u32, u16, u16, [u8; 8]);

const CLSID_MM_DEVICE_ENUMERATOR: GUID =
    GUID(0xBCDE0395, 0xE52F, 0x467C, [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E]);
const IID_IMM_DEVICE_ENUMERATOR: GUID =
    GUID(0xA95664D2, 0x9614, 0x4F35, [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6]);
const IID_IAUDIO_SESSION_MANAGER2: GUID =
    GUID(0x77AA99A0, 0x1BD6, 0x484F, [0x8B, 0xC7, 0x2C, 0x65, 0x4C, 0x9A, 0x9B, 0x6F]);
const IID_IAUDIO_SESSION_CONTROL2: GUID =
    GUID(0xBFB7FF88, 0x7239, 0x4FC9, [0x8F, 0xA2, 0x07, 0xC9, 0x50, 0xBE, 0x9C, 0x6D]);
const IID_ISIMPLE_AUDIO_VOLUME: GUID =
    GUID(0x87CE5498, 0x68D6, 0x44E5, [0x92, 0x15, 0x6D, 0xA4, 0x7E, 0xF8, 0x83, 0xD8]);

const CLSCTX_ALL: u32 = 0x17;
const E_RENDER: i32 = 0;
const DEVICE_STATE_ACTIVE: u32 = 1;

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> HRESULT;
    fn CoCreateInstance(clsid: *const GUID, outer: Obj, ctx: u32, iid: *const GUID, out: *mut Obj) -> HRESULT;
    fn CoTaskMemFree(p: *mut c_void);
}

/// Method `i` of a COM object's vtable (0-2 are IUnknown's QueryInterface, AddRef, Release).
unsafe fn method(obj: Obj, i: usize) -> *const c_void {
    let vtbl = *(obj as *const *const *const c_void);
    *vtbl.add(i)
}

unsafe fn release(obj: Obj) {
    if !obj.is_null() {
        let f: extern "system" fn(Obj) -> u32 = std::mem::transmute(method(obj, 2));
        f(obj);
    }
}

unsafe fn query(obj: Obj, iid: &GUID) -> Option<Obj> {
    let f: extern "system" fn(Obj, *const GUID, *mut Obj) -> HRESULT = std::mem::transmute(method(obj, 0));
    let mut out: Obj = std::ptr::null_mut();
    (f(obj, iid, &mut out) >= 0 && !out.is_null()).then_some(out)
}

/// Which sessions to change.
pub enum Target<'a> {
    /// Sessions of every process with this exe file name (case-insensitive), e.g. all test windows.
    Exe(&'a str),
    /// Sessions of these process ids.
    Pids(&'a [u32]),
}

/// Set the mute switch of every matching audio session. Returns how many sessions matched
/// (0: the process has not opened its audio yet, or is not running).
pub fn set_mute(target: &Target, mute: bool) -> Result<usize, String> {
    unsafe {
        // Any apartment works for these objects; a thread already initialised differently is fine.
        CoInitializeEx(std::ptr::null_mut(), 0);
        let mut enumerator: Obj = std::ptr::null_mut();
        let hr = CoCreateInstance(&CLSID_MM_DEVICE_ENUMERATOR, std::ptr::null_mut(), CLSCTX_ALL, &IID_IMM_DEVICE_ENUMERATOR, &mut enumerator);
        if hr < 0 || enumerator.is_null() {
            return Err(format!("cannot open Windows audio (CoCreateInstance 0x{hr:08x})"));
        }
        let mut matched = 0;
        // IMMDeviceEnumerator::EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
        let enum_endpoints: extern "system" fn(Obj, i32, u32, *mut Obj) -> HRESULT = std::mem::transmute(method(enumerator, 3));
        let mut devices: Obj = std::ptr::null_mut();
        if enum_endpoints(enumerator, E_RENDER, DEVICE_STATE_ACTIVE, &mut devices) >= 0 && !devices.is_null() {
            let count: extern "system" fn(Obj, *mut u32) -> HRESULT = std::mem::transmute(method(devices, 3));
            let item: extern "system" fn(Obj, u32, *mut Obj) -> HRESULT = std::mem::transmute(method(devices, 4));
            let mut n = 0u32;
            count(devices, &mut n);
            for d in 0..n {
                let mut device: Obj = std::ptr::null_mut();
                if item(devices, d, &mut device) >= 0 && !device.is_null() {
                    matched += mute_on_device(device, target, mute);
                    release(device);
                }
            }
            release(devices);
        }
        release(enumerator);
        Ok(matched)
    }
}

unsafe fn mute_on_device(device: Obj, target: &Target, mute: bool) -> usize {
    // IMMDevice::Activate(IID_IAudioSessionManager2)
    let activate: extern "system" fn(Obj, *const GUID, u32, *mut c_void, *mut Obj) -> HRESULT = std::mem::transmute(method(device, 3));
    let mut manager: Obj = std::ptr::null_mut();
    if activate(device, &IID_IAUDIO_SESSION_MANAGER2, CLSCTX_ALL, std::ptr::null_mut(), &mut manager) < 0 || manager.is_null() {
        return 0;
    }
    // IAudioSessionManager2::GetSessionEnumerator
    let get_enum: extern "system" fn(Obj, *mut Obj) -> HRESULT = std::mem::transmute(method(manager, 5));
    let mut sessions: Obj = std::ptr::null_mut();
    let mut matched = 0;
    if get_enum(manager, &mut sessions) >= 0 && !sessions.is_null() {
        let count: extern "system" fn(Obj, *mut i32) -> HRESULT = std::mem::transmute(method(sessions, 3));
        let get: extern "system" fn(Obj, i32, *mut Obj) -> HRESULT = std::mem::transmute(method(sessions, 4));
        let mut n = 0i32;
        count(sessions, &mut n);
        for i in 0..n {
            let mut control: Obj = std::ptr::null_mut();
            if get(sessions, i, &mut control) < 0 || control.is_null() {
                continue;
            }
            if let Some(control2) = query(control, &IID_IAUDIO_SESSION_CONTROL2) {
                if session_matches(control2, target) {
                    if let Some(volume) = query(control, &IID_ISIMPLE_AUDIO_VOLUME) {
                        // ISimpleAudioVolume::SetMute(BOOL, eventContext)
                        let set: extern "system" fn(Obj, i32, *const GUID) -> HRESULT = std::mem::transmute(method(volume, 5));
                        if set(volume, mute as i32, std::ptr::null()) >= 0 {
                            matched += 1;
                        }
                        release(volume);
                    }
                }
                release(control2);
            }
            release(control);
        }
        release(sessions);
    }
    release(manager);
    matched
}

unsafe fn session_matches(control2: Obj, target: &Target) -> bool {
    match target {
        Target::Pids(pids) => {
            // IAudioSessionControl2::GetProcessId
            let get_pid: extern "system" fn(Obj, *mut u32) -> HRESULT = std::mem::transmute(method(control2, 14));
            let mut pid = 0u32;
            get_pid(control2, &mut pid);
            pid != 0 && pids.contains(&pid)
        }
        Target::Exe(exe) => {
            // IAudioSessionControl2::GetSessionIdentifier: "...|\Device\...\<exe>%b{...}"
            let get_id: extern "system" fn(Obj, *mut *mut u16) -> HRESULT = std::mem::transmute(method(control2, 12));
            let mut p: *mut u16 = std::ptr::null_mut();
            if get_id(control2, &mut p) < 0 || p.is_null() {
                return false;
            }
            let mut len = 0;
            while *p.add(len) != 0 {
                len += 1;
            }
            let id = String::from_utf16_lossy(std::slice::from_raw_parts(p, len)).to_lowercase();
            CoTaskMemFree(p as *mut c_void);
            id.contains(&format!("\\{}%", exe.to_lowercase()))
        }
    }
}

/// Every audio session Windows lists: (device number, process id, session identifier). For
/// diagnosing a mute that matched nothing.
pub fn list() -> Result<Vec<(u32, u32, String)>, String> {
    let mut out = Vec::new();
    unsafe {
        CoInitializeEx(std::ptr::null_mut(), 0);
        let mut enumerator: Obj = std::ptr::null_mut();
        let hr = CoCreateInstance(&CLSID_MM_DEVICE_ENUMERATOR, std::ptr::null_mut(), CLSCTX_ALL, &IID_IMM_DEVICE_ENUMERATOR, &mut enumerator);
        if hr < 0 || enumerator.is_null() {
            return Err(format!("cannot open Windows audio (CoCreateInstance 0x{hr:08x})"));
        }
        let enum_endpoints: extern "system" fn(Obj, i32, u32, *mut Obj) -> HRESULT = std::mem::transmute(method(enumerator, 3));
        let mut devices: Obj = std::ptr::null_mut();
        let hr = enum_endpoints(enumerator, E_RENDER, DEVICE_STATE_ACTIVE, &mut devices);
        if hr < 0 || devices.is_null() {
            release(enumerator);
            return Err(format!("EnumAudioEndpoints failed (0x{hr:08x})"));
        }
        let count: extern "system" fn(Obj, *mut u32) -> HRESULT = std::mem::transmute(method(devices, 3));
        let item: extern "system" fn(Obj, u32, *mut Obj) -> HRESULT = std::mem::transmute(method(devices, 4));
        let mut n = 0u32;
        count(devices, &mut n);
        for d in 0..n {
            let mut device: Obj = std::ptr::null_mut();
            if item(devices, d, &mut device) < 0 || device.is_null() {
                continue;
            }
            let activate: extern "system" fn(Obj, *const GUID, u32, *mut c_void, *mut Obj) -> HRESULT = std::mem::transmute(method(device, 3));
            let mut manager: Obj = std::ptr::null_mut();
            let hr = activate(device, &IID_IAUDIO_SESSION_MANAGER2, CLSCTX_ALL, std::ptr::null_mut(), &mut manager);
            if hr < 0 || manager.is_null() {
                out.push((d, 0, format!("Activate failed 0x{hr:08x}")));
                release(device);
                continue;
            }
            let get_enum: extern "system" fn(Obj, *mut Obj) -> HRESULT = std::mem::transmute(method(manager, 5));
            let mut sessions: Obj = std::ptr::null_mut();
            if get_enum(manager, &mut sessions) >= 0 && !sessions.is_null() {
                let count: extern "system" fn(Obj, *mut i32) -> HRESULT = std::mem::transmute(method(sessions, 3));
                let get: extern "system" fn(Obj, i32, *mut Obj) -> HRESULT = std::mem::transmute(method(sessions, 4));
                let mut k = 0i32;
                count(sessions, &mut k);
                for i in 0..k {
                    let mut control: Obj = std::ptr::null_mut();
                    if get(sessions, i, &mut control) < 0 || control.is_null() {
                        continue;
                    }
                    if let Some(c2) = query(control, &IID_IAUDIO_SESSION_CONTROL2) {
                        let get_pid: extern "system" fn(Obj, *mut u32) -> HRESULT = std::mem::transmute(method(c2, 14));
                        let mut pid = 0u32;
                        get_pid(c2, &mut pid);
                        let get_id: extern "system" fn(Obj, *mut *mut u16) -> HRESULT = std::mem::transmute(method(c2, 12));
                        let mut p: *mut u16 = std::ptr::null_mut();
                        let mut id = String::new();
                        if get_id(c2, &mut p) >= 0 && !p.is_null() {
                            let mut len = 0;
                            while *p.add(len) != 0 {
                                len += 1;
                            }
                            id = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
                            CoTaskMemFree(p as *mut c_void);
                        }
                        let mute = match query(control, &IID_ISIMPLE_AUDIO_VOLUME) {
                            Some(v) => {
                                let get: extern "system" fn(Obj, *mut i32) -> HRESULT = std::mem::transmute(method(v, 6));
                                let mut m = 0i32;
                                let hr = get(v, &mut m);
                                release(v);
                                if hr < 0 { format!("GetMute 0x{hr:08x}") } else if m != 0 { "muted".into() } else { "sound on".into() }
                            }
                            None => "no volume interface".into(),
                        };
                        out.push((d, pid, format!("{id} [{mute}]")));
                        release(c2);
                    }
                    release(control);
                }
                release(sessions);
            }
            release(manager);
            release(device);
        }
        release(devices);
        release(enumerator);
    }
    Ok(out)
}

/// The multiplayer test's exe: both test windows run it.
pub const TEST_EXE: &str = "teardown_modtest.exe";

static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Keep the test windows' mute switch at `mute` for `secs` seconds, in the background: a game
/// opens its audio a few seconds after it starts, and a window that joins later gets a new
/// session. A newer call replaces an older one.
pub fn hold(mute: bool, secs: u64) {
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end && GENERATION.load(Ordering::SeqCst) == generation {
            let _ = set_mute(&Target::Exe(TEST_EXE), mute);
            std::thread::sleep(Duration::from_millis(250));
        }
    });
}
