//! CoreFoundation 最小 FFI 工具（仅供 AX / CGWindowList 解析用）。
//! 与 sources.rs 里的 CF 读取相互独立（那里只读偏好，这里读 AX/CG 对象）。

use std::ffi::{c_char, c_void, CString};
use std::ptr;

pub type CFTypeRef = *const c_void;
pub type CFStringRef = *const c_void;
pub type CFArrayRef = *const c_void;
pub type CFDictionaryRef = *const c_void;
pub type CFNumberRef = *const c_void;

pub const K_CF_UTF8: u32 = 0x0800_0100;
pub const K_CF_NUMBER_DOUBLE_TYPE: i32 = 13;
pub const K_CF_NUMBER_SINT32_TYPE: i32 = 3;
pub const K_CF_NUMBER_SINT64_TYPE: i32 = 4;

pub const CF_TYPE_STRING: usize = 7;
pub const CF_TYPE_NUMBER: usize = 22;
pub const CF_TYPE_DICTIONARY: usize = 19;
pub const CF_TYPE_ARRAY: usize = 19; // 实际不相等，运行时用 CFArrayGetTypeID 比较

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    pub fn CFRelease(cf: CFTypeRef);
    pub fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> u8;
    pub fn CFGetTypeID(cf: CFTypeRef) -> usize;
    pub fn CFStringGetTypeID() -> usize;
    pub fn CFArrayGetTypeID() -> usize;
    pub fn CFDictionaryGetTypeID() -> usize;
    pub fn CFNumberGetTypeID() -> usize;
    pub fn CFBooleanGetTypeID() -> usize;
    pub fn CFBooleanGetValue(b: CFTypeRef) -> u8;
    pub fn CFStringCreateWithCString(
        alloc: *const c_void,
        s: *const c_char,
        enc: u32,
    ) -> CFStringRef;
    pub fn CFStringGetLength(s: CFStringRef) -> isize;
    pub fn CFStringGetMaximumSizeForEncoding(len: isize, enc: u32) -> isize;
    pub fn CFStringGetCString(s: CFStringRef, buf: *mut c_char, size: isize, enc: u32) -> u8;
    pub fn CFArrayGetCount(a: CFArrayRef) -> isize;
    pub fn CFArrayGetValueAtIndex(a: CFArrayRef, i: isize) -> *const c_void;
    pub fn CFDictionaryGetValue(d: CFDictionaryRef, key: *const c_void) -> *const c_void;
    pub fn CFNumberGetValue(num: CFNumberRef, t: i32, out: *mut c_void) -> u8;
    pub fn CFDictionaryCreate(
        allocator: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
    pub static kCFBooleanTrue: CFTypeRef;
    pub static kCFTypeDictionaryKeyCallBacks: c_void;
    pub static kCFTypeDictionaryValueCallBacks: c_void;
}

/// +1 持有的 CF 对象；Drop 时 CFRelease。
pub struct OwnedCf(pub CFTypeRef);

impl OwnedCf {
    pub fn new(raw: CFTypeRef) -> Option<OwnedCf> {
        if raw.is_null() {
            None
        } else {
            Some(OwnedCf(raw))
        }
    }

    pub fn as_ptr(&self) -> CFTypeRef {
        self.0
    }
}

impl Drop for OwnedCf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

/// 创建 CFString（+1，用 OwnedCf 释放）。
pub fn cf_string(s: &str) -> Option<OwnedCf> {
    let c = CString::new(s).ok()?;
    let raw = unsafe { CFStringCreateWithCString(ptr::null(), c.as_ptr(), K_CF_UTF8) };
    OwnedCf::new(raw)
}

/// CFString -> Rust String。
///
/// # Safety
/// `s` 必须是有效的 CFStringRef。
pub unsafe fn string_from_cf(s: CFStringRef) -> Option<String> {
    if s.is_null() {
        return None;
    }
    let len = CFStringGetLength(s);
    let max = CFStringGetMaximumSizeForEncoding(len, K_CF_UTF8);
    if max < 0 {
        return None;
    }
    let mut buf = vec![0u8; max as usize + 4];
    let ok = CFStringGetCString(
        s,
        buf.as_mut_ptr() as *mut c_char,
        buf.len() as isize,
        K_CF_UTF8,
    );
    if ok == 0 {
        return None;
    }
    let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8(buf[..nul].to_vec()).ok()
}

/// # Safety
/// `v` 必须是有效 CFTypeRef；仅当实际是 CFString 时返回 Some。
pub unsafe fn cf_to_string(v: CFTypeRef) -> Option<String> {
    if v.is_null() || CFGetTypeID(v) != CFStringGetTypeID() {
        return None;
    }
    string_from_cf(v)
}

/// # Safety
/// `v` 必须是有效 CFTypeRef；仅当实际是 CFNumber 时返回 Some（按 double 读）。
pub unsafe fn cf_to_f64(v: CFTypeRef) -> Option<f64> {
    if v.is_null() || CFGetTypeID(v) != CFNumberGetTypeID() {
        return None;
    }
    let mut out: f64 = 0.0;
    let ok = CFNumberGetValue(
        v,
        K_CF_NUMBER_DOUBLE_TYPE,
        &mut out as *mut f64 as *mut c_void,
    );
    if ok != 0 {
        Some(out)
    } else {
        None
    }
}

/// # Safety
/// `v` 必须是有效 CFTypeRef；仅当实际是 CFNumber 时返回 Some（按 i64 读）。
pub unsafe fn cf_to_i64(v: CFTypeRef) -> Option<i64> {
    if v.is_null() || CFGetTypeID(v) != CFNumberGetTypeID() {
        return None;
    }
    let mut out: i64 = 0;
    let ok = CFNumberGetValue(
        v,
        K_CF_NUMBER_SINT64_TYPE,
        &mut out as *mut i64 as *mut c_void,
    );
    if ok != 0 {
        Some(out)
    } else {
        None
    }
}

/// 构造只含一个 key=CFBooleanTrue 的字典（AXIsProcessTrustedWithOptions 用）。
pub fn cf_bool_dict(key: CFStringRef, value: CFTypeRef) -> Option<OwnedCf> {
    unsafe {
        let keys: [*const c_void; 1] = [key];
        let values: [*const c_void; 1] = [value];
        let raw = CFDictionaryCreate(
            ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const c_void,
        );
        OwnedCf::new(raw)
    }
}
