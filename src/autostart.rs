//! 开机自启：写 `HKCU\...\Run` 键，实现「自动启用、减少点击」。
//! 首次运行静默写入 exe 路径，之后每次开机自动启动。

use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::HSTRING;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "RecentFolderDock";

/// RAII 封装，避免泄漏注册表句柄。
struct KeyGuard(HKEY);
impl Drop for KeyGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn open_run_key() -> Option<KeyGuard> {
    let hpath = HSTRING::from(RUN_KEY);
    let mut hkey = HKEY::default();
    let err = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &hpath,
            None,
            KEY_QUERY_VALUE | KEY_SET_VALUE,
            &mut hkey,
        )
    };
    (err.0 == 0).then(|| KeyGuard(hkey))
}

/// 是否已启用开机自启（Run 键里存在本程序值）。
pub fn is_enabled() -> bool {
    let Some(key) = open_run_key() else {
        return false;
    };
    let hname = HSTRING::from(VALUE_NAME);
    let mut ty = REG_SZ;
    let mut len = 0u32;
    let err = unsafe { RegQueryValueExW(key.0, &hname, None, Some(&mut ty), None, Some(&mut len)) };
    err.0 == 0
}

/// 启用开机自启：写入当前 exe 路径。返回是否成功。
pub fn enable() -> bool {
    if is_enabled() {
        return true;
    }
    let exe = match std::env::current_exe() {
        Ok(p) => p.to_string_lossy().to_string(),
        Err(_) => return false,
    };
    let Some(key) = open_run_key() else {
        return false;
    };
    let hname = HSTRING::from(VALUE_NAME);
    // REG_SZ：UTF-16 字节 + 结尾 null。
    let mut data: Vec<u8> = Vec::with_capacity(exe.len() * 2 + 2);
    for unit in exe.encode_utf16() {
        data.extend_from_slice(&unit.to_le_bytes());
    }
    data.extend_from_slice(&[0, 0]);
    let err = unsafe { RegSetValueExW(key.0, &hname, None, REG_SZ, Some(&data)) };
    err.0 == 0
}

/// 关闭开机自启：删除 Run 键里的本程序值。返回是否成功。
pub fn disable() -> bool {
    if !is_enabled() {
        return true;
    }
    let Some(key) = open_run_key() else {
        return false;
    };
    let hname = HSTRING::from(VALUE_NAME);
    let err = unsafe { RegDeleteValueW(key.0, &hname) };
    err.0 == 0
}
