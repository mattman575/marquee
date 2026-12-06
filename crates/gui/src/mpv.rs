//! Minimal libmpv binding (client API 2.x + OpenGL render API), loaded at run
//! time with `dlopen`: building needs no libmpv headers or library, and without
//! libmpv installed marquee still runs, falling back to spawning `mpv`.
//!
//! Only what the embedded player uses is bound. ABI per mpv's client.h,
//! render.h and render_gl.h (checked against client API 2.6 / mpv 0.42).

use std::ffi::{CStr, CString, c_char, c_double, c_int, c_void};
use std::sync::OnceLock;

#[repr(C)]
pub struct Handle {
    _private: [u8; 0],
}

#[repr(C)]
pub struct RenderContext {
    _private: [u8; 0],
}

#[repr(C)]
pub struct RawEvent {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

#[repr(C)]
pub struct RawProperty {
    name: *const c_char,
    format: c_int,
    data: *mut c_void,
}

#[repr(C)]
pub struct RawStartFile {
    playlist_entry_id: i64,
}

#[repr(C)]
pub struct RawEndFile {
    reason: c_int,
    error: c_int,
    playlist_entry_id: i64,
    playlist_insert_id: i64,
    playlist_insert_num_entries: c_int,
}

#[repr(C)]
pub struct RenderParam {
    pub kind: c_int,
    pub data: *mut c_void,
}

pub type GetProcAddress = unsafe extern "C" fn(ctx: *mut c_void, name: *const c_char) -> *mut c_void;

#[repr(C)]
pub struct OpenGlInitParams {
    pub get_proc_address: GetProcAddress,
    pub get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
pub struct OpenGlFbo {
    pub fbo: c_int,
    pub w: c_int,
    pub h: c_int,
    pub internal_format: c_int,
}

// render.h
pub const RENDER_PARAM_INVALID: c_int = 0;
pub const RENDER_PARAM_API_TYPE: c_int = 1;
pub const RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
pub const RENDER_PARAM_OPENGL_FBO: c_int = 3;
pub const RENDER_PARAM_FLIP_Y: c_int = 4;
pub const RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;
pub const RENDER_UPDATE_FRAME: u64 = 1;
pub const RENDER_API_TYPE_OPENGL: &CStr = c"opengl";

// client.h
pub const FORMAT_NONE: c_int = 0;
pub const FORMAT_STRING: c_int = 1;
pub const FORMAT_FLAG: c_int = 3;
pub const FORMAT_DOUBLE: c_int = 5;
const EVENT_SHUTDOWN: c_int = 1;
const EVENT_START_FILE: c_int = 6;
const EVENT_END_FILE: c_int = 7;
const EVENT_FILE_LOADED: c_int = 8;
const EVENT_SEEK: c_int = 20;
const EVENT_PROPERTY_CHANGE: c_int = 22;
pub const END_FILE_EOF: c_int = 0;
pub const END_FILE_ERROR: c_int = 4;
pub const END_FILE_REDIRECT: c_int = 5;

macro_rules! api {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        #[allow(non_snake_case)]
        pub struct Api {
            $(pub $name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
        }

        impl Api {
            unsafe fn load(lib: *mut c_void) -> Result<Api, String> {
                Ok(Api {
                    $($name: unsafe {
                        let sym = libc::dlsym(lib, concat!(stringify!($name), "\0").as_ptr().cast());
                        if sym.is_null() {
                            return Err(format!("libmpv lacks {}", stringify!($name)));
                        }
                        std::mem::transmute::<*mut c_void, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(sym)
                    },)*
                })
            }
        }
    };
}

api! {
    mpv_client_api_version: fn() -> std::ffi::c_ulong;
    mpv_error_string: fn(c_int) -> *const c_char;
    mpv_free: fn(*mut c_void);
    mpv_create: fn() -> *mut Handle;
    mpv_initialize: fn(*mut Handle) -> c_int;
    mpv_terminate_destroy: fn(*mut Handle);
    mpv_set_option_string: fn(*mut Handle, *const c_char, *const c_char) -> c_int;
    mpv_command: fn(*mut Handle, *mut *const c_char) -> c_int;
    mpv_set_property_string: fn(*mut Handle, *const c_char, *const c_char) -> c_int;
    mpv_get_property_string: fn(*mut Handle, *const c_char) -> *mut c_char;
    mpv_observe_property: fn(*mut Handle, u64, *const c_char, c_int) -> c_int;
    mpv_wait_event: fn(*mut Handle, c_double) -> *mut RawEvent;
    mpv_wakeup: fn(*mut Handle);
    mpv_render_context_create: fn(*mut *mut RenderContext, *mut Handle, *mut RenderParam) -> c_int;
    mpv_render_context_set_update_callback: fn(*mut RenderContext, Option<unsafe extern "C" fn(*mut c_void)>, *mut c_void);
    mpv_render_context_update: fn(*mut RenderContext) -> u64;
    mpv_render_context_render: fn(*mut RenderContext, *mut RenderParam) -> c_int;
    mpv_render_context_free: fn(*mut RenderContext);
}

/// The loaded library (once per process; never unloaded).
pub fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| {
        let lib = ["libmpv.so.2", "libmpv.so"].iter().find_map(|name| {
            let name = CString::new(*name).unwrap();
            let lib = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            (!lib.is_null()).then_some(lib)
        });
        let lib = lib.ok_or_else(|| "libmpv not found (install mpv, which ships libmpv.so.2)".to_owned())?;
        let api = unsafe { Api::load(lib)? };
        let major = unsafe { (api.mpv_client_api_version)() } >> 16;
        if major != 2 {
            return Err(format!("unsupported libmpv client API {major}.x (need 2.x)"));
        }
        Ok(api)
    })
    .as_ref()
    .map_err(Clone::clone)
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

/// An mpv core. All client API calls are thread-safe; `wait_event` must only
/// be called from one thread.
pub struct Mpv {
    api: &'static Api,
    handle: *mut Handle,
}

unsafe impl Send for Mpv {}
unsafe impl Sync for Mpv {}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    None,
    Flag(bool),
    Double(f64),
    Str(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    None,
    Shutdown,
    StartFile {
        entry: i64,
    },
    EndFile {
        entry: i64,
        reason: c_int,
        error: c_int,
    },
    FileLoaded,
    /// A seek started (the new position follows as a `time-pos` change).
    Seek,
    Property {
        id: u64,
        value: Value,
    },
    Other,
}

impl Mpv {
    /// Create and initialize a core. `options` are set before initialization
    /// (failures there are returned as warnings, not errors).
    pub fn new(options: &[(String, String)]) -> Result<(Mpv, Vec<String>), String> {
        let api = api()?;
        let handle = unsafe { (api.mpv_create)() };
        if handle.is_null() {
            return Err("mpv_create failed".into());
        }
        let mpv = Mpv { api, handle };
        let mut warnings = Vec::new();
        for (k, v) in options {
            let (kc, vc) = (cstr(k), cstr(v));
            let rc = unsafe { (api.mpv_set_option_string)(handle, kc.as_ptr(), vc.as_ptr()) };
            if rc < 0 {
                warnings.push(format!("mpv option {k}={v}: {}", mpv.error(rc)));
            }
        }
        let rc = unsafe { (api.mpv_initialize)(handle) };
        if rc < 0 {
            return Err(format!("mpv_initialize: {}", mpv.error(rc)));
        }
        Ok((mpv, warnings))
    }

    pub fn error(&self, code: c_int) -> String {
        unsafe { CStr::from_ptr((self.api.mpv_error_string)(code)) }.to_string_lossy().into_owned()
    }

    fn check(&self, rc: c_int) -> Result<(), String> {
        if rc < 0 { Err(self.error(rc)) } else { Ok(()) }
    }

    pub fn command(&self, args: &[&str]) -> Result<(), String> {
        let owned: Vec<CString> = args.iter().map(|a| cstr(a)).collect();
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        self.check(unsafe { (self.api.mpv_command)(self.handle, ptrs.as_mut_ptr()) })
    }

    pub fn set(&self, name: &str, value: &str) -> Result<(), String> {
        let (n, v) = (cstr(name), cstr(value));
        self.check(unsafe { (self.api.mpv_set_property_string)(self.handle, n.as_ptr(), v.as_ptr()) })
    }

    pub fn get(&self, name: &str) -> Option<String> {
        let n = cstr(name);
        let p = unsafe { (self.api.mpv_get_property_string)(self.handle, n.as_ptr()) };
        if p.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
        unsafe { (self.api.mpv_free)(p.cast()) };
        Some(s)
    }

    pub fn observe(&self, id: u64, name: &str, format: c_int) -> Result<(), String> {
        let n = cstr(name);
        self.check(unsafe { (self.api.mpv_observe_property)(self.handle, id, n.as_ptr(), format) })
    }

    /// Wake a thread blocked in `wait_event`.
    pub fn wakeup(&self) {
        unsafe { (self.api.mpv_wakeup)(self.handle) }
    }

    /// Next event (blocks up to `timeout` seconds; `Event::None` on timeout).
    pub fn wait_event(&self, timeout: f64) -> Event {
        let ev = unsafe { &*(self.api.mpv_wait_event)(self.handle, timeout) };
        unsafe {
            match ev.event_id {
                0 => Event::None,
                EVENT_SHUTDOWN => Event::Shutdown,
                EVENT_FILE_LOADED => Event::FileLoaded,
                EVENT_SEEK => Event::Seek,
                EVENT_START_FILE => Event::StartFile { entry: (*ev.data.cast::<RawStartFile>()).playlist_entry_id },
                EVENT_END_FILE => {
                    let e = &*ev.data.cast::<RawEndFile>();
                    Event::EndFile { entry: e.playlist_entry_id, reason: e.reason, error: e.error }
                }
                EVENT_PROPERTY_CHANGE => {
                    let p = &*ev.data.cast::<RawProperty>();
                    let value = match p.format {
                        FORMAT_FLAG if !p.data.is_null() => Value::Flag(*p.data.cast::<c_int>() != 0),
                        FORMAT_DOUBLE if !p.data.is_null() => Value::Double(*p.data.cast::<f64>()),
                        FORMAT_STRING if !p.data.is_null() => {
                            let s = *p.data.cast::<*const c_char>();
                            Value::Str(if s.is_null() {
                                String::new()
                            } else {
                                CStr::from_ptr(s).to_string_lossy().into_owned()
                            })
                        }
                        _ => Value::None,
                    };
                    Event::Property { id: ev.reply_userdata, value }
                }
                _ => Event::Other,
            }
        }
    }

    pub fn api(&self) -> &'static Api {
        self.api
    }

    pub fn raw(&self) -> *mut Handle {
        self.handle
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        unsafe { (self.api.mpv_terminate_destroy)(self.handle) }
    }
}
