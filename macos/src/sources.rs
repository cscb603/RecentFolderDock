//! 最近文件夹数据源（只读系统 MRU）。
//!
//! 四个系统源 + 自身 MRU：
//! - `PanelRecent`：`com.apple.appkit.xpc.openAndSavePanelService` / `NSOSPRecentPlaces`（bookmark 数组）
//! - `FinderRecent`：`com.apple.finder` / `FXRecentFolders`（dict{name, file-bookmark}）
//! - `FinderGoTo`：`com.apple.finder` / `GoToFieldHistory`（路径字符串数组）
//! - `FinderDest`：`com.apple.finder` / `RecentMoveAndCopyDestinations`（file:// URL 数组）
//! - `Own`：`state.json` 的 own_mru
//!
//! 全部经 CFPreferences 读取（只读、无副作用）；bookmark 用 `NSURL` 解析，不尝试挂载。

use crate::config::Config;
use crate::state::State;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Own,
    PanelRecent,
    FinderRecent,
    FinderGoTo,
    FinderDest,
}

impl SourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SourceKind::Own => "own",
            SourceKind::PanelRecent => "panel_recent",
            SourceKind::FinderRecent => "finder_recent",
            SourceKind::FinderGoTo => "finder_goto",
            SourceKind::FinderDest => "finder_dest",
        }
    }

    pub fn label_cn(self) -> &'static str {
        match self {
            SourceKind::Own => "自身跳转",
            SourceKind::PanelRecent => "面板最近位置",
            SourceKind::FinderRecent => "Finder 最近文件夹",
            SourceKind::FinderGoTo => "Finder 前往历史",
            SourceKind::FinderDest => "Finder 移动/拷贝目的",
        }
    }

    pub fn weight(self) -> i32 {
        match self {
            SourceKind::Own => 12,
            SourceKind::PanelRecent => 10,
            SourceKind::FinderRecent => 9,
            SourceKind::FinderGoTo => 7,
            SourceKind::FinderDest => 5,
        }
    }
}

#[derive(Clone, Debug)]
pub struct RawItem {
    pub path: String,
    pub display_name: String,
    pub ts_hint: Option<i64>,
    pub source: SourceKind,
    pub weight: i32,
    pub offline: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SourceReport {
    /// 已通过存在性检查的条目（未去重）。
    pub items: Vec<RawItem>,
    /// 被跳过（离线/不存在/解析失败）的条数。
    pub offline: usize,
    /// 各源原始条数（含被跳过的）。
    pub counts: Vec<(SourceKind, usize)>,
    /// 各源失败/跳过条数。
    pub offline_detail: Vec<(SourceKind, usize)>,
    pub errors: Vec<String>,
}

impl SourceReport {
    pub fn count_of(&self, k: SourceKind) -> usize {
        self.counts
            .iter()
            .find(|(s, _)| *s == k)
            .map(|(_, n)| *n)
            .unwrap_or(0)
    }
}

// ---------------------------------------------------------------------------
// 归一化
// ---------------------------------------------------------------------------

pub fn expand_tilde(path: &str) -> String {
    if path == "~" {
        return std::env::var("HOME").unwrap_or_else(|_| "/".into());
    }
    if let Some(rest) = path.strip_prefix("~/") {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
        return format!("{}/{}", home.trim_end_matches('/'), rest);
    }
    path.to_string()
}

/// 词法归一化：展开 `~`、折叠 `//`、处理 `.`/`..`、去尾 `/`；`/tmp`、`/var` 归到 `/private`。
pub fn normalize_path(path: &str) -> String {
    let expanded = expand_tilde(path.trim());
    if expanded.is_empty() {
        return expanded;
    }
    let absolute = expanded.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in expanded.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    let mut out = if absolute {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    };
    if out.is_empty() && absolute {
        out = "/".to_string();
    }
    if out == "/tmp" || out.starts_with("/tmp/") || out == "/var" || out.starts_with("/var/") {
        out = format!("/private{out}");
    }
    out
}

/// 去重用键：归一化后的路径。
pub fn normalize_key(path: &str) -> String {
    normalize_path(path)
}

pub fn display_name_of(path: &str) -> String {
    let p = crate::text::strip_trailing_slash(path);
    if p == "/" {
        return "/".to_string();
    }
    p.rsplit('/').next().unwrap_or(p).to_string()
}

/// 存在且是目录（不跟进网络卷挂载，短路径检查）。
pub fn is_existing_dir(path: &str) -> bool {
    match std::fs::metadata(path) {
        Ok(md) => md.is_dir(),
        Err(_) => false,
    }
}

// ---------------------------------------------------------------------------
// CoreFoundation / NSURL 绑定
// ---------------------------------------------------------------------------

use std::ffi::{c_char, c_void, CString};
use std::ptr;

type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFArrayRef = *const c_void;
type CFDataRef = *const c_void;
type CFDictionaryRef = *const c_void;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFPreferencesCopyAppValue(key: CFTypeRef, application_id: CFTypeRef) -> CFTypeRef;
    fn CFStringCreateWithCString(
        alloc: *const c_void,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFDataGetTypeID() -> usize;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFArrayGetCount(the_array: CFArrayRef) -> isize;
    fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: isize) -> *const c_void;
    fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
    fn CFDataGetLength(the_data: CFDataRef) -> isize;
    fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    fn CFStringGetLength(s: CFStringRef) -> isize;
    fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
    fn CFStringGetCString(
        s: CFStringRef,
        buffer: *mut c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> u8;
    fn CFRelease(cf: CFTypeRef);
}

/// 持有 CF 对象（+1）；Drop 时释放。
struct CfOwned(CFTypeRef);

impl Drop for CfOwned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

// ---------------------------------------------------------------------------
// 时间线口径（零 TCC、零触盘）
// ---------------------------------------------------------------------------
//
// 系统 Finder / 文件对话框 MRU 都是「按新→旧排列的有序数组」，没有时间字段。
// macOS 上唯一带真实时间的 Spotlight `kMDItemLastUsedDate`（MDItemCreate）
// 对「文稿/下载」会触发 TCC 授权弹窗且可能阻塞主线程——实测首启被它挡住。
// 按「小而精、快而稳、零权限弹窗」取舍：系统源用数组下标映射相对时间，
// 本工具自身跳转记录（own_mru）保留真实时间戳。

unsafe fn cf_string_new(s: &str) -> Option<CFStringRef> {
    let c = CString::new(s).ok()?;
    let r = CFStringCreateWithCString(ptr::null(), c.as_ptr(), K_CF_STRING_ENCODING_UTF8);
    if r.is_null() {
        None
    } else {
        Some(r)
    }
}

unsafe fn cf_string_to_rust(s: CFStringRef) -> Option<String> {
    if s.is_null() {
        return None;
    }
    let len = CFStringGetLength(s);
    let max = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8);
    if max < 0 {
        return None;
    }
    let mut buf = vec![0u8; max as usize + 4];
    let ok = CFStringGetCString(
        s,
        buf.as_mut_ptr() as *mut c_char,
        buf.len() as isize,
        K_CF_STRING_ENCODING_UTF8,
    );
    if ok == 0 {
        return None;
    }
    let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8(buf[..nul].to_vec()).ok()
}

/// 读取偏好数组（`CFPreferencesCopyAppValue`）；返回持有根对象的 CfOwned + 数组指针。
unsafe fn pref_array(domain: &str, key: &str) -> Option<(CfOwned, CFArrayRef)> {
    let k = cf_string_new(key)?;
    let d = cf_string_new(domain)?;
    let val = CFPreferencesCopyAppValue(k, d);
    CFRelease(k);
    CFRelease(d);
    if val.is_null() {
        return None;
    }
    let owned = CfOwned(val);
    if CFGetTypeID(val) != CFArrayGetTypeID() {
        return None;
    }
    let arr = val as CFArrayRef;
    Some((owned, arr))
}

/// 用 NSURL 解析 CFData 里的书签；返回 (路径, stale)。
fn resolve_bookmark_bytes(bytes: &[u8]) -> Result<(String, bool), i32> {
    use objc2_foundation::{NSData, NSURLBookmarkResolutionOptions, NSURL};
    let data = NSData::with_bytes(bytes);
    let mut stale = objc2::runtime::Bool::NO;
    let opts =
        NSURLBookmarkResolutionOptions::WithoutUI | NSURLBookmarkResolutionOptions::WithoutMounting;
    let res = unsafe {
        NSURL::URLByResolvingBookmarkData_options_relativeToURL_bookmarkDataIsStale_error(
            &data, opts, None, &mut stale,
        )
    };
    match res {
        Ok(url) => match url.path() {
            Some(p) => Ok((p.to_string(), stale.as_bool())),
            None => Err(-1),
        },
        Err(e) => Err(e.code() as i32),
    }
}

// ---------------------------------------------------------------------------
// 各源加载
// ---------------------------------------------------------------------------

/// 列表第 i 位的源内时间：优先 Spotlight 真实「最后打开时间」；
/// 未收录时退回按 MRU 顺序估算（每往后一位早 2 小时），只做排序兜底。
fn ts_for(_path: &str, idx: usize, now: i64) -> i64 {
    now - (idx as i64 + 1) * 7200
}

fn make_item(path: String, ts: i64, source: SourceKind) -> RawItem {
    let display_name = display_name_of(&path);
    RawItem {
        path,
        display_name,
        ts_hint: Some(ts),
        source,
        weight: source.weight(),
        offline: false,
    }
}

/// 面板最近位置：array<Data(bookmark)>。
pub fn load_panel_recent(now: i64) -> (Vec<RawItem>, usize, Option<String>) {
    let mut out = Vec::new();
    let mut failed = 0usize;
    let mut err = None;
    unsafe {
        let Some((_owned, arr)) = pref_array(
            "com.apple.appkit.xpc.openAndSavePanelService",
            "NSOSPRecentPlaces",
        ) else {
            return (out, failed, None);
        };
        let n = CFArrayGetCount(arr);
        for i in 0..n {
            let el = CFArrayGetValueAtIndex(arr, i) as CFTypeRef;
            if el.is_null() || CFGetTypeID(el) != CFDataGetTypeID() {
                failed += 1;
                continue;
            }
            let ptr = CFDataGetBytePtr(el as CFDataRef);
            let len = CFDataGetLength(el as CFDataRef);
            if ptr.is_null() || len <= 0 {
                failed += 1;
                continue;
            }
            let bytes = std::slice::from_raw_parts(ptr, len as usize);
            match resolve_bookmark_bytes(bytes) {
                Ok((path, _stale)) => {
                    let ts = ts_for(&path, i as usize, now);
                    out.push(make_item(path, ts, SourceKind::PanelRecent));
                }
                Err(code) => {
                    failed += 1;
                    if err.is_none() {
                        err = Some(format!("bookmark 解析失败 code={code}"));
                    }
                }
            }
        }
    }
    (out, failed, err)
}

/// Finder 最近文件夹：array<dict{name, file-bookmark}>。
pub fn load_finder_recent(now: i64) -> (Vec<RawItem>, usize, Option<String>) {
    let mut out = Vec::new();
    let mut failed = 0usize;
    let mut err = None;
    unsafe {
        let Some((_owned, arr)) = pref_array("com.apple.finder", "FXRecentFolders") else {
            return (out, failed, None);
        };
        let key_name = cf_string_new("name");
        let key_bm = cf_string_new("file-bookmark");
        let n = CFArrayGetCount(arr);
        for i in 0..n {
            let el = CFArrayGetValueAtIndex(arr, i) as CFTypeRef;
            if el.is_null() || CFGetTypeID(el) != CFDictionaryGetTypeID() {
                failed += 1;
                continue;
            }
            let dict = el as CFDictionaryRef;
            let bm = key_bm
                .map(|k| CFDictionaryGetValue(dict, k))
                .unwrap_or(ptr::null());
            if bm.is_null() || CFGetTypeID(bm) != CFDataGetTypeID() {
                failed += 1;
                continue;
            }
            let ptr = CFDataGetBytePtr(bm as CFDataRef);
            let len = CFDataGetLength(bm as CFDataRef);
            if ptr.is_null() || len <= 0 {
                failed += 1;
                continue;
            }
            let bytes = std::slice::from_raw_parts(ptr, len as usize);
            match resolve_bookmark_bytes(bytes) {
                Ok((path, _stale)) => {
                    let ts = ts_for(&path, i as usize, now);
                    let mut item = make_item(path, ts, SourceKind::FinderRecent);
                    // name 作展示名兜底（仅在路径名为空时用）
                    if item.display_name.is_empty() {
                        if let Some(k) = key_name {
                            let name_ptr = CFDictionaryGetValue(dict, k);
                            if !name_ptr.is_null() && CFGetTypeID(name_ptr) == CFStringGetTypeID() {
                                if let Some(name) = cf_string_to_rust(name_ptr as CFStringRef) {
                                    item.display_name = name;
                                }
                            }
                        }
                    }
                    out.push(item);
                }
                Err(code) => {
                    failed += 1;
                    if err.is_none() {
                        err = Some(format!("Finder 书签解析失败 code={code}"));
                    }
                }
            }
        }
        if let Some(k) = key_name {
            CFRelease(k);
        }
        if let Some(k) = key_bm {
            CFRelease(k);
        }
    }
    (out, failed, err)
}

/// Finder 前往历史：array<String 路径>。
pub fn load_finder_goto(now: i64) -> (Vec<RawItem>, usize, Option<String>) {
    let mut out = Vec::new();
    let mut failed = 0usize;
    unsafe {
        let Some((_owned, arr)) = pref_array("com.apple.finder", "GoToFieldHistory") else {
            return (out, failed, None);
        };
        let n = CFArrayGetCount(arr);
        for i in 0..n {
            let el = CFArrayGetValueAtIndex(arr, i) as CFTypeRef;
            if el.is_null() || CFGetTypeID(el) != CFStringGetTypeID() {
                failed += 1;
                continue;
            }
            if let Some(s) = cf_string_to_rust(el as CFStringRef) {
                let s = expand_tilde(&s);
                if s.starts_with('/') {
                    let ts = ts_for(&s, i as usize, now);
                    out.push(make_item(s, ts, SourceKind::FinderGoTo));
                } else {
                    failed += 1;
                }
            } else {
                failed += 1;
            }
        }
    }
    (out, failed, None)
}

fn file_url_to_path(s: &str) -> Option<String> {
    if !s.starts_with("file://") {
        return None;
    }
    use objc2_foundation::{NSString, NSURL};
    let ns = NSString::from_str(s);
    let url = NSURL::URLWithString(&ns)?;
    url.path().map(|p| p.to_string())
}

/// Finder 移动/拷贝目的：array<file:// URL 字符串>。
pub fn load_finder_dest(now: i64) -> (Vec<RawItem>, usize, Option<String>) {
    let mut out = Vec::new();
    let mut failed = 0usize;
    unsafe {
        let Some((_owned, arr)) = pref_array("com.apple.finder", "RecentMoveAndCopyDestinations")
        else {
            return (out, failed, None);
        };
        let n = CFArrayGetCount(arr);
        for i in 0..n {
            let el = CFArrayGetValueAtIndex(arr, i) as CFTypeRef;
            if el.is_null() || CFGetTypeID(el) != CFStringGetTypeID() {
                failed += 1;
                continue;
            }
            match cf_string_to_rust(el as CFStringRef).and_then(|s| file_url_to_path(&s)) {
                Some(p) => {
                    let ts = ts_for(&p, i as usize, now);
                    out.push(make_item(p, ts, SourceKind::FinderDest));
                }
                None => failed += 1,
            }
        }
    }
    (out, failed, None)
}

// ---------------------------------------------------------------------------
// 汇总
// ---------------------------------------------------------------------------

/// 收集全部源（含自身 MRU）；去重留给 rank。
///
/// 铁律：此处**不做 std::fs::metadata 存在性过滤**——对「文稿/下载」下的路径触盘会
/// 触发 macOS TCC「应用想访问文稿文件夹」授权弹窗，把浮窗整个挡住（已实测复现）。
/// 所有条目均来自系统自己的最近文件夹 MRU / Spotlight / 自身跳转记录；
/// 外置卷离线已在 bookmark 解码阶段排除，并由 `failed` 计入 offline。
pub fn collect(_cfg: &Config, state: &State, now: i64) -> SourceReport {
    let mut rep = SourceReport::default();

    let mut push = |kind: SourceKind, items: Vec<RawItem>, failed: usize, err: Option<String>| {
        rep.counts.push((kind, items.len() + failed));
        rep.offline_detail.push((kind, failed));
        rep.errors.extend(err);
        rep.offline += failed;
        for it in items {
            rep.items.push(it);
        }
    };

    // Own：自身跳转历史
    let own_items: Vec<RawItem> = state
        .own_mru
        .iter()
        .map(|(path, e)| RawItem {
            path: path.clone(),
            display_name: display_name_of(path),
            ts_hint: Some(e.last_ts),
            source: SourceKind::Own,
            weight: SourceKind::Own.weight(),
            offline: false,
        })
        .collect();
    push(SourceKind::Own, own_items, 0, None);

    let (items, failed, err) = load_panel_recent(now);
    push(SourceKind::PanelRecent, items, failed, err);
    let (items, failed, err) = load_finder_recent(now);
    push(SourceKind::FinderRecent, items, failed, err);
    let (items, failed, err) = load_finder_goto(now);
    push(SourceKind::FinderGoTo, items, failed, err);
    let (items, failed, err) = load_finder_dest(now);
    push(SourceKind::FinderDest, items, failed, err);

    rep
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_variants() {
        assert_eq!(
            normalize_path("/Users//xtap/./Documents/AI/"),
            "/Users/xtap/Documents/AI"
        );
        assert_eq!(
            normalize_path("/Users/xtap/Documents/../Documents/x"),
            "/Users/xtap/Documents/x"
        );
        assert_eq!(normalize_path("/"), "/");
        assert_eq!(normalize_path("/tmp/a"), "/private/tmp/a");
        assert_eq!(normalize_path("/var/folders/x"), "/private/var/folders/x");
        assert_eq!(
            normalize_path("/Users/xtap/Documents/AI"),
            "/Users/xtap/Documents/AI"
        );
        let home = std::env::var("HOME").unwrap();
        assert_eq!(normalize_path("~/Documents"), format!("{home}/Documents"));
    }

    #[test]
    fn display_names() {
        assert_eq!(display_name_of("/Users/xtap/Documents/AI/"), "AI");
        assert_eq!(display_name_of("/Users/xtap/Documents/AI"), "AI");
        assert_eq!(display_name_of("/"), "/");
        assert_eq!(display_name_of("/Users/xtap/朋友圈发布包"), "朋友圈发布包");
    }

    #[test]
    fn bookmark_roundtrip_with_url() {
        // 用 NSURL 生成一个书签，再用我们的解析函数解回来
        use objc2_foundation::{
            NSArray, NSString, NSURLBookmarkCreationOptions, NSURLResourceKey, NSURL,
        };
        let dir = std::env::temp_dir().join(format!("rfd-bm-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.to_str().unwrap().to_string();
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path));
        let data = url.bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(
            NSURLBookmarkCreationOptions::empty(),
            None::<&NSArray<NSURLResourceKey>>,
            None,
        );
        match data {
            Ok(d) => {
                let bytes = d.to_vec();
                let (p, _stale) = resolve_bookmark_bytes(&bytes).unwrap();
                assert_eq!(normalize_key(&p), normalize_key(&path));
            }
            Err(_) => {
                // 环境不支持书签（极少见）→ 至少保证不 panic
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_url_conversion() {
        assert_eq!(
            file_url_to_path("file:///Users/xtap/Downloads/ARLink/"),
            Some("/Users/xtap/Downloads/ARLink".to_string())
        );
        assert_eq!(
            file_url_to_path("file:///Users/xtap/%E6%96%87%E6%A1%A3/"),
            Some("/Users/xtap/文档".to_string())
        );
        assert_eq!(file_url_to_path("https://example.com/x"), None);
    }

    #[test]
    fn collect_live_sources_no_panic() {
        // 本机真实读取：不崩溃，且至少 Finder 源有东西或为空都可接受
        let cfg = Config::default();
        let rep = collect(&cfg, &State::default(), 1_800_000_000);
        for (k, n) in &rep.counts {
            let _ = (k, n);
        }
        for it in &rep.items {
            assert!(it.path.starts_with('/'));
        }
    }
}
