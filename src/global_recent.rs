//! 全局实时来源（跨程序，Windows 原生对话框不提供）。
//!
//! v4.0 精简稳定版：只保留可信的实时来源
//! - `IShellWindows` COM：当前仍开着的资源管理器窗口路径（「刚打开又没关」），
//!   按顶层窗口 Z 序排列（最上层 = 最新打开/激活）。
//! - `MRUListEx` 读取：供 `ComDlg32` 系列注册表键按真实最近使用顺序排列。
//!
//! ShellBags 的键 LastWriteTime 属于父键，会被 Explorer 状态刷新，
//! 把一批没打开过的目录伪装成「刚刚」，故彻底移除，不再参与排序。

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance,
    CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Registry::{HKEY, RegQueryValueExW};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Shell::{IShellWindows, IWebBrowser2};
use windows::Win32::UI::WindowsAndMessaging::{GW_HWNDNEXT, GetTopWindow, GetWindow};
use windows::core::{GUID, HSTRING, IUnknown, Interface, PCWSTR};

use crate::config;

/// `ShellWindows` CLSID（微软官方 Shell 枚举接口）。
const CLSID_SHELL_WINDOWS: GUID = GUID::from_values(
    0x9BA05972,
    0xF6A8,
    0x11CF,
    [0xA4, 0x42, 0x00, 0xA0, 0xC9, 0x0A, 0x8F, 0x39],
);

/// 一条带真实访问时间的全局文件夹记录。
pub struct GlobalEntry {
    pub path: String,
    /// Unix 秒，越大越新。
    pub accessed: u64,
    /// 顶层窗口 Z 序名次（0 = 最上层，即最新打开/激活的窗口）；非窗口来源为 usize::MAX。
    pub z_rank: usize,
}

/// 顶层窗口 Z 序（从最上层开始，0 = 前景/最新窗口）。
/// 用来区分「刚打开的窗口」与「一直开着的旧窗口」：IShellWindows 的枚举顺序
/// 通常是创建顺序而非激活顺序，不能当实时性依据。
fn top_level_z_order() -> Vec<isize> {
    let mut out = Vec::new();
    unsafe {
        let Ok(mut h) = GetTopWindow(None) else {
            return out;
        };
        let mut guard = 0;
        while !h.0.is_null() && guard < 300 {
            out.push(h.0 as isize);
            let Ok(next) = GetWindow(h, GW_HWNDNEXT) else {
                break;
            };
            h = next;
            guard += 1;
        }
    }
    out
}

/// 当前仍打开的资源管理器窗口路径（实时性最高，按 Z 序从新到旧）。
pub fn open_explorer_windows() -> Vec<GlobalEntry> {
    let mut out = Vec::new();
    let z_order = top_level_z_order();
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let need_uninit = hr.is_ok();
    let Ok(sw) = (unsafe {
        CoCreateInstance::<Option<&IUnknown>, IShellWindows>(
            &CLSID_SHELL_WINDOWS,
            None,
            CLSCTX_LOCAL_SERVER | CLSCTX_INPROC_SERVER,
        )
    }) else {
        if need_uninit {
            unsafe { CoUninitialize() };
        }
        return out;
    };

    let now = config::now_secs();
    if let Ok(count) = unsafe { sw.Count() } {
        for i in 0..count.min(40) {
            let mut v = VARIANT::default();
            unsafe {
                let inner = &mut *v.Anonymous.Anonymous;
                inner.vt = VT_I4;
                inner.Anonymous.lVal = i;
            }
            let Ok(item) = (unsafe { sw.Item(&v) }) else {
                continue;
            };
            let Ok(browser) = item.cast::<IWebBrowser2>() else {
                continue;
            };
            let Ok(url) = (unsafe { browser.LocationURL() }) else {
                continue;
            };
            let hwnd = unsafe { browser.HWND() }.map(|v| v.0).unwrap_or(0);
            let z_rank = z_order
                .iter()
                .position(|&h| h == hwnd)
                .unwrap_or(usize::MAX - 1);
            if let Some(path) = decode_location_url(&String::from_utf16_lossy(&url))
                && is_valid_local_path(&path)
            {
                out.push(GlobalEntry {
                    path,
                    accessed: now,
                    z_rank,
                });
            }
        }
    }
    if need_uninit {
        unsafe { CoUninitialize() };
    }
    out
}

/// 读取 `MRUListEx`（REG_BINARY：小端 DWORD 序列，以 0xFFFFFFFF 结束）。
/// 返回槽位号的实际最近使用顺序，位置越靠前越新。
pub(crate) fn mru_list_ex(hkey: HKEY) -> Vec<u32> {
    let name = HSTRING::from("MRUListEx");
    let name = PCWSTR(name.as_ptr());
    let mut size = 0u32;
    let err = unsafe { RegQueryValueExW(hkey, name, None, None, None, Some(&raw mut size)) };
    if err.0 != 0 || size < 4 {
        return Vec::new();
    }
    let mut buf = vec![0u8; size as usize];
    let err = unsafe {
        RegQueryValueExW(
            hkey,
            name,
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&raw mut size),
        )
    };
    if err.0 != 0 {
        return Vec::new();
    }
    let len = (size as usize).min(buf.len());
    buf[..len]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .take_while(|&v| v != u32::MAX)
        .collect()
}

/// `IShellWindows::LocationURL` → 本地路径（支持 `file:///C:/...` 与 `C:\...`）。
fn decode_location_url(url: &str) -> Option<String> {
    let s = url.trim();
    let raw = if let Some(rest) = s.strip_prefix("file:///") {
        rest
    } else if s.len() >= 2 && s.as_bytes()[1] == b':' {
        s
    } else {
        return None;
    };
    let decoded = percent_decode(raw);
    let path = decoded.replace('/', "\\");
    (!path.is_empty()).then_some(path)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn is_valid_local_path(path: &str) -> bool {
    std::path::Path::new(path).is_absolute()
        && !path.contains("::{")
        && !path.to_ascii_lowercase().starts_with("c:\\windows")
        && !path.to_ascii_lowercase().contains("$recycle.bin")
}
