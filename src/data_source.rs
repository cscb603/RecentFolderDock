//! 数据源层：严格按时序分层（v4.0 稳定版）。
//!
//! 用户明确要求：简单、按最近打开时序、稳定，不要「最近没打开的目录也冒到前面」，
//! 弹窗必须秒开。因此摒弃一切猜测性权重（深度加分、点击频次、ShellBags 键时间戳），
//! 只按可信时序严格分层：
//! 0. 手动置顶（pinned）
//! 1. 当前仍开着的资源管理器窗口（`IShellWindows`，按 Z 序，最上层 = 最新打开）
//! 2. 对话框/地址栏真实 MRU（`OpenSavePidlMRU`、`TypedPaths`，按 MRUListEx 顺序）
//! 3. 当前程序历史（`LastVisitedPidlMRU`，按 MRUListEx 顺序）
//!
//! 第 2 层由后台线程定时刷新到内存缓存，弹窗只读缓存 + 实时枚举当前窗口（<50ms）。
//! ShellBags 的键 LastWriteTime 属于父键，会被 Explorer 状态刷新，把一批没打开过的
//! 目录伪装成「刚刚」，故整条链路移除，从根上保证顺序稳定。
//! 原则：纯只读 `KEY_READ`、失败跳过不崩溃、存在性校验只对最终入选项做。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use crate::config::{self, Config, UsageStore};
use crate::global_recent;

use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW,
    RegQueryInfoKeyW,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{GPFIDL_DEFAULT, SHGetPathFromIDListEx};
use windows::core::{HSTRING, PWSTR};

/// 分组：0 = 全局实时时间线，1 = 当前程序上次目录历史。
pub const GROUP_GLOBAL: u8 = 0;
pub const GROUP_PROGRAM: u8 = 1;

/// 一条「最近文件夹」记录。
#[derive(Debug, Clone)]
pub struct RecentFolder {
    /// 规范化后的绝对路径（无尾斜杠，根盘符保留 `C:\`）。
    pub path: String,
    /// 真实访问时间（Unix 秒，越大越新；第二组为 MRU 相对时间）。
    pub accessed: u64,
    /// 来源标签，便于日志核对。
    pub source: &'static str,
    /// 展示分组（GROUP_GLOBAL / GROUP_PROGRAM）。
    pub group: u8,
    /// 排序层级：0 = 置顶，1 = 当前打开的 Explorer 窗口，2 = 真实 MRU，3 = 程序历史。
    /// 层级严格优先于任何时间戳，保证顺序稳定。
    tier: u8,
    /// 当前窗口的 Z 序名次（0 = 最上层/最新打开）；非窗口来源为 usize::MAX。
    z_rank: usize,
    /// 同层内排序依据：窗口为真实 Unix 秒，MRU 层为递减序号（越大越新）。
    score: i64,
}

/// 三处对话框 MRU 的注册表路径。
const KEY_LAST_VISITED: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\ComDlg32\LastVisitedPidlMRU";
const KEY_OPEN_SAVE: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\ComDlg32\OpenSavePidlMRU";
const KEY_TYPED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\TypedPaths";
const KEY_COMDLG32: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\ComDlg32";

/// 排序层级（严格优先于任何时间戳）。
const TIER_PINNED: u8 = 0;
const TIER_WINDOW: u8 = 1;
const TIER_MRU: u8 = 2;
const TIER_PROGRAM: u8 = 3;
/// 有当前程序时为第二组预留的最多名额（避免历史挤掉全局时间线）。
const PROGRAM_HISTORY_SLOTS: usize = 2;

/// 真实 MRU 后台缓存：弹窗零等待，后台线程定时刷新（绝不阻塞主线程）。
static MRU_CACHE: LazyLock<Mutex<Vec<RecentFolder>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// 后台预热 / 刷新 MRU 缓存（主程序独立线程 & CLI 验收调用）。
pub fn refresh_mru_cache() {
    let items = collect_mru_history();
    let mut c = MRU_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *c = items;
}

/// 事件驱动后台刷新：盯住 ComDlg32 子树，对话框 MRU 一变立刻刷缓存；
/// 空闲时线程阻塞在内核事件上（0 CPU），2 秒超时兜底覆盖 TypedPaths 与事件竞态。
pub fn run_mru_watcher() {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Registry::{
        REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME, RegNotifyChangeKeyValue,
    };
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    loop {
        let ok = std::panic::catch_unwind(|| {
            refresh_mru_cache();
            let Some(k) = open_read(KEY_COMDLG32) else {
                std::thread::sleep(std::time::Duration::from_secs(2));
                return;
            };
            let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
                return;
            };
            let reg = unsafe {
                RegNotifyChangeKeyValue(
                    k.0,
                    true,
                    REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_CHANGE_NAME,
                    Some(event),
                    true,
                )
            };
            if reg.is_ok() {
                let _ = unsafe { WaitForSingleObject(event, 2000) };
            } else {
                // 注册表监听失败时退避，避免 CPU 忙等。
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
            let _ = unsafe { CloseHandle(event) };
        });
        if ok.is_err() {
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    }
}

/// 读取已缓存的 MRU 列表（微秒级，无注册表遍历）。
fn cached_mru() -> Vec<RecentFolder> {
    MRU_CACHE.lock().map(|c| c.clone()).unwrap_or_default()
}

/// 后台缓存是否已就绪（供 `--diag` 核对）。
pub fn mru_cache_ready() -> bool {
    MRU_CACHE.lock().map(|c| !c.is_empty()).unwrap_or(false)
}

/// RAII 封装，避免泄漏注册表句柄。
struct KeyGuard(HKEY);
impl Drop for KeyGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// 读取全部来源，按「全局时间线 → 当前程序历史」分组排序后返回。
/// `current_program` 为当前发起文件对话框的程序名（如 `QQ.exe`）；
/// 无对话框呼出时传 `None`，第二组退化为最近 2 条全局对话框历史。
pub fn load_recent_folders(
    config: &Config,
    _usage: &UsageStore,
    current_program: Option<&str>,
) -> Vec<RecentFolder> {
    // 弹窗路径：实时枚举当前窗口（~35ms）+ 读 MRU 内存缓存 + 当前程序历史（~5ms）。
    let window = collect_open_windows(config);
    let program = collect_program_history(current_program);
    rank_global(window, cached_mru(), program, config)
}

/// 当前仍开着的资源管理器窗口：严格按 Z 序（最上层 = 最新打开）。
fn collect_open_windows(config: &Config) -> Vec<RecentFolder> {
    let mut collector = GlobalCollector::default();
    let now = config::now_secs();
    for e in global_recent::open_explorer_windows() {
        collector.push(e.path, e.accessed.min(now), "window", TIER_WINDOW, e.z_rank);
    }
    let mut items = collector.items;
    items.retain(|f| !is_banned(&f.path, config));
    items
}

/// 对话框/地址栏真实 MRU（后台线程定时采集，弹窗不直接调用）。
fn collect_mru_history() -> Vec<RecentFolder> {
    let mut collector = GlobalCollector::default();
    let mut seq = 0u64;

    // 1) OpenSavePidlMRU：严格按 MRUListEx 相对序（不伪造绝对时间戳）。
    if let Some(key) = open_read(KEY_OPEN_SAVE) {
        for sub in enum_subkeys(key.0) {
            let Some(sub_key) = open_read_sub(key.0, &sub) else {
                continue;
            };
            let order = global_recent::mru_list_ex(sub_key.0);
            let mut found: Vec<(usize, String)> = Vec::new();
            for (name, data, _) in enum_values(sub_key.0) {
                let Ok(idx) = name.trim_end_matches('\0').parse::<u32>() else {
                    continue;
                };
                if let Some(path) = pidl_to_path(&data) {
                    let pos = order
                        .iter()
                        .position(|&x| x == idx)
                        .unwrap_or(1_000 + idx as usize);
                    found.push((pos, path));
                }
            }
            found.sort_by_key(|(pos, _)| *pos);
            // 每个扩展分子键只取 MRU 前 12 项：既覆盖「最近」，又避免数百次 Shell PIDL 解析拖慢弹窗。
            for (_, path) in found.into_iter().take(12) {
                seq += 1;
                collector.push(path, u64::MAX - seq, "opensave", TIER_MRU, usize::MAX);
            }
        }
    }

    // 2) TypedPaths：地址栏手敲过的路径，按 MRU 相对序补充。
    if let Some(key) = open_read(KEY_TYPED) {
        let mut count = 0;
        'typed: for (_, data, _) in enum_values(key.0) {
            if let Some(path) = wide_to_string(&data) {
                for p in path.split('\0').map(str::trim) {
                    if p.is_empty() {
                        continue;
                    }
                    seq += 1;
                    collector.push(p.to_string(), u64::MAX - seq, "typed", TIER_MRU, usize::MAX);
                    count += 1;
                    if count >= 20 {
                        break 'typed;
                    }
                }
            }
        }
    }

    collector.items
}

/// 第二组：当前程序上次打开目录历史（`LastVisitedPidlMRU`，严格按 MRUListEx 顺序）。
fn collect_program_history(current_program: Option<&str>) -> Vec<RecentFolder> {
    let Some(key) = open_read(KEY_LAST_VISITED) else {
        return Vec::new();
    };
    let order = global_recent::mru_list_ex(key.0);
    let mut items: Vec<RecentFolder> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for (name, data, _) in enum_values(key.0) {
        let Ok(idx) = name.trim_end_matches('\0').parse::<u32>() else {
            continue;
        };
        let Some((program, pidl)) = split_program_and_pidl(&data) else {
            continue;
        };
        // 有当前程序时只留它的历史；无程序时取全局最近若干条作兜底。
        let hit = match current_program {
            Some(cur) => program.eq_ignore_ascii_case(cur),
            None => items.len() < PROGRAM_HISTORY_SLOTS,
        };
        if !hit {
            continue;
        }
        let Some(path) = pidl_to_path(&pidl) else {
            continue;
        };
        if !global_recent::is_valid_local_path(&path) {
            continue;
        }
        let normalized = normalize(&path);
        if normalized.is_empty() || !seen.insert(normalized.to_ascii_lowercase()) {
            continue;
        }
        let pos = order
            .iter()
            .position(|&x| x == idx)
            .unwrap_or(1_000 + idx as usize);
        items.push(RecentFolder {
            path: normalized,
            accessed: u64::MAX.saturating_sub(pos as u64 + 1),
            source: "lastvisited",
            group: GROUP_PROGRAM,
            tier: TIER_PROGRAM,
            z_rank: usize::MAX,
            score: u64::MAX.saturating_sub(pos as u64 + 1) as i64,
        });
    }
    items
}

/// 严格按时序分层排序：置顶 → 当前窗口(Z序) → 真实 MRU → 程序历史 → ShellBags 兜底。
/// 不掺任何深度/频次猜测权重，顺序稳定可预期。
fn rank_global(
    window: Vec<RecentFolder>,
    mru: Vec<RecentFolder>,
    program: Vec<RecentFolder>,
    config: &Config,
) -> Vec<RecentFolder> {
    let now = config::now_secs();
    let global: Vec<RecentFolder> = window
        .into_iter()
        .chain(mru)
        .filter(|f| !is_banned(&f.path, config))
        .map(|mut f| {
            f.score = f.accessed as i64;
            f
        })
        .collect();

    let (mut pinned, mut normal): (Vec<RecentFolder>, Vec<RecentFolder>) =
        global.into_iter().partition(|f| {
            config
                .pinned
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&f.path))
        });

    // CLI `--pin` 可指定不在任何 MRU 中的路径，补入有效项。
    let existing: HashSet<String> = pinned
        .iter()
        .chain(normal.iter())
        .map(|f| f.path.to_ascii_lowercase())
        .collect();
    for p in &config.pinned {
        if !existing.contains(&p.to_ascii_lowercase())
            && !is_banned(p, config)
            && is_valid(&normalize(p))
        {
            pinned.push(RecentFolder {
                path: normalize(p),
                accessed: now,
                source: "pinned",
                group: GROUP_GLOBAL,
                tier: TIER_PINNED,
                z_rank: usize::MAX,
                score: i64::MAX,
            });
        }
    }

    pinned.sort_by_key(|a| std::cmp::Reverse(a.score));
    normal.sort_by(|a, b| {
        a.tier
            .cmp(&b.tier)
            .then_with(|| a.z_rank.cmp(&b.z_rank))
            .then_with(|| b.score.cmp(&a.score))
            .then_with(|| b.accessed.cmp(&a.accessed))
            .then_with(|| a.path.cmp(&b.path))
    });
    normal = drop_overlapping_parents(normal);

    // 名额分配：全局时间线优先，最多给程序历史留 2 个名额。
    let reserve = if program.is_empty() {
        0
    } else {
        PROGRAM_HISTORY_SLOTS.min(config.max_items / 3)
    };
    let global_quota = config.max_items.saturating_sub(reserve);
    let mut ordered: Vec<RecentFolder> = pinned
        .into_iter()
        .chain(normal)
        .take(global_quota)
        .collect();

    // 第二组：与已选项完全重复的不入列，按 MRU 顺序补足剩余名额。
    let mut program_seen: HashSet<String> = ordered
        .iter()
        .map(|f| f.path.to_ascii_lowercase())
        .collect();
    for f in program {
        if ordered.len() >= config.max_items {
            break;
        }
        if is_banned(&f.path, config) || !program_seen.insert(f.path.to_ascii_lowercase()) {
            continue;
        }
        ordered.push(f);
    }

    // 存在性筛选（唯一会 stat 磁盘的地方）：按最终顺序逐条验，攒够 max_items 即停。
    // 文件→父目录的换算也在这里做（入选路径才 stat，断开的网络盘不会卡住弹窗）。
    let mut out: Vec<RecentFolder> = Vec::with_capacity(config.max_items);
    for f in ordered {
        let mut path = f.path;
        if !path.starts_with("\\\\") {
            if !path_exists_cached(&path) {
                continue; // 已失效：不占名额，自动往后补位
            }
            let p = Path::new(&path);
            if p.is_file() {
                match p.parent().map(|d| normalize(&d.to_string_lossy())) {
                    Some(parent) if !parent.is_empty() => path = parent,
                    _ => continue,
                }
            }
        }
        if out.iter().any(|o| o.path.eq_ignore_ascii_case(&path)) {
            continue;
        }
        out.push(RecentFolder {
            path,
            accessed: f.accessed,
            source: f.source,
            group: f.group,
            tier: f.tier,
            z_rank: f.z_rank,
            score: f.score,
        });
        if out.len() >= config.max_items {
            break;
        }
    }
    out
}

/// 父子目录冗余过滤：按当前顺序保留时序最前的一条，剔除其祖先/后代。
fn drop_overlapping_parents(items: Vec<RecentFolder>) -> Vec<RecentFolder> {
    let mut out: Vec<RecentFolder> = Vec::with_capacity(items.len());
    for f in items {
        let low = f.path.trim_end_matches('\\').to_ascii_lowercase();
        let conflict = out.iter().any(|o| {
            let ol = o.path.trim_end_matches('\\').to_ascii_lowercase();
            low.starts_with(&format!("{ol}\\")) || ol.starts_with(&format!("{low}\\"))
        });
        if !conflict {
            out.push(f);
        }
    }
    out
}

fn is_banned(path: &str, config: &Config) -> bool {
    config.banned.iter().any(|b| b.eq_ignore_ascii_case(path))
}

/// 全局来源收集器：按规范化路径（小写）判重，保留更高层级、更新时间与更高优先级来源。
#[derive(Default)]
struct GlobalCollector {
    items: Vec<RecentFolder>,
    seen: HashMap<String, usize>,
}

impl GlobalCollector {
    fn push(&mut self, path: String, accessed: u64, source: &'static str, tier: u8, z_rank: usize) {
        // 收集阶段零磁盘访问（不 is_file、不 exists）：文件→父目录的换算与存在性
        // 检查一并推迟到 rank_global 最终筛选，只对入选路径 stat —— 避免数百条
        // 候选逐条 stat，断开的网络盘把首次弹窗卡住数秒。
        if !global_recent::is_valid_local_path(&path) {
            return;
        }
        let normalized = normalize(&path);
        if normalized.is_empty() {
            return;
        }
        let key = normalized.to_ascii_lowercase();
        if let Some(&i) = self.seen.get(&key) {
            let cur = &mut self.items[i];
            let better_tier = tier < cur.tier;
            let better_time = accessed > cur.accessed
                || (accessed == cur.accessed && source_rank(source) < source_rank(cur.source));
            if better_tier || (tier == cur.tier && better_time) {
                cur.tier = tier;
                cur.z_rank = z_rank;
                cur.accessed = accessed;
                cur.source = source;
            }
            return;
        }
        self.seen.insert(key, self.items.len());
        self.items.push(RecentFolder {
            path: normalized,
            accessed,
            source,
            group: GROUP_GLOBAL,
            tier,
            z_rank,
            score: 0,
        });
    }
}

fn source_rank(source: &str) -> u8 {
    match source {
        "window" => 0,
        "shellbags" => 1,
        "pinned" => 2,
        "opensave" => 3,
        "typed" => 4,
        _ => 5,
    }
}

/// 规范化：去首尾空白与尾斜杠（保留根目录盘符形态如 `C:\`）。
fn normalize(path: &str) -> String {
    let mut p = path.trim().to_string();
    while p.len() > 3 && (p.ends_with('\\') || p.ends_with('/')) {
        p.pop();
    }
    p
}

/// 打开 `HKCU` 下的只读子键。
fn open_read(path: &str) -> Option<KeyGuard> {
    let hpath = HSTRING::from(path);
    let mut hkey = HKEY::default();
    let err = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &hpath, None, KEY_READ, &mut hkey) };
    (err.0 == 0).then(|| KeyGuard(hkey))
}

/// 打开某键下的只读子键。
fn open_read_sub(parent: HKEY, name: &str) -> Option<KeyGuard> {
    let hname = HSTRING::from(name);
    let mut hkey = HKEY::default();
    let err = unsafe { RegOpenKeyExW(parent, &hname, None, KEY_READ, &mut hkey) };
    (err.0 == 0).then(|| KeyGuard(hkey))
}

/// 枚举某键下全部值，返回 (值名, 二进制数据, 枚举序号)。
fn enum_values(hkey: HKEY) -> Vec<(String, Vec<u8>, u32)> {
    let mut out = Vec::new();
    let mut count = 0u32;
    let mut max_name = 0u32;
    let mut max_data = 0u32;
    let err = unsafe {
        RegQueryInfoKeyW(
            hkey,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(&raw mut count),
            Some(&raw mut max_name),
            Some(&raw mut max_data),
            None,
            None,
        )
    };
    if err.0 != 0 || count == 0 {
        return out;
    }

    for i in 0..count {
        let mut name_buf = vec![0u16; (max_name + 1) as usize];
        let mut name_len = max_name + 1;
        let mut data_buf = vec![0u8; (max_data + 1) as usize];
        let mut data_len = max_data + 1;
        let err = unsafe {
            RegEnumValueW(
                hkey,
                i,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &raw mut name_len,
                None,
                None,
                Some(data_buf.as_mut_ptr()),
                Some(&raw mut data_len),
            )
        };
        if err.0 != 0 {
            continue;
        }
        name_buf.truncate(name_len as usize);
        data_buf.truncate(data_len as usize);
        out.push((String::from_utf16_lossy(&name_buf), data_buf, i));
    }
    out
}

/// 枚举某键下全部子键名。
fn enum_subkeys(hkey: HKEY) -> Vec<String> {
    let mut out = Vec::new();
    let mut count = 0u32;
    let mut max_len = 0u32;
    let err = unsafe {
        RegQueryInfoKeyW(
            hkey,
            None,
            None,
            None,
            Some(&raw mut count),
            Some(&raw mut max_len),
            None,
            None,
            None,
            None,
            None,
            None,
        )
    };
    if err.0 != 0 || count == 0 {
        return out;
    }

    for i in 0..count {
        let mut name_buf = vec![0u16; (max_len + 1) as usize];
        let mut name_len = max_len + 1;
        let err = unsafe {
            RegEnumKeyExW(
                hkey,
                i,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &raw mut name_len,
                None,
                None,
                None,
                None,
            )
        };
        if err.0 != 0 {
            continue;
        }
        name_buf.truncate(name_len as usize);
        out.push(String::from_utf16_lossy(&name_buf));
    }
    out
}

/// 解析 `LastVisitedPidlMRU` 的值：UTF-16 程序名 + 单个 null 终止符 + PIDL 二进制。
/// （实测格式：程序名后紧跟一个 `\0`，而非白皮书初稿所写的双零。）
fn split_program_and_pidl(data: &[u8]) -> Option<(String, Vec<u8>)> {
    if data.len() < 4 || !data.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    let name_end = units.iter().position(|&c| c == 0)?;
    let raw = String::from_utf16_lossy(&units[..name_end]);
    let program = Path::new(&raw)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or(raw);
    if program.is_empty() {
        return None;
    }
    let pidl_start = (name_end + 1) * 2;
    (pidl_start < data.len()).then(|| (program, data[pidl_start..].to_vec()))
}

/// PIDL 二进制 → 文件系统路径。首选 `SHGetPathFromIDListEx`（支持长路径）。
fn pidl_to_path(pidl_bytes: &[u8]) -> Option<String> {
    if pidl_bytes.is_empty() {
        return None;
    }
    let pidl = pidl_bytes.as_ptr() as *const ITEMIDLIST;
    let mut buf = [0u16; 1024];
    let ok = unsafe { SHGetPathFromIDListEx(pidl, &mut buf, GPFIDL_DEFAULT) };
    if ok.0 == 0 {
        return None; // 虚拟项 / 无效 PIDL，跳过。
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let path = String::from_utf16_lossy(&buf[..end]);
    (!path.is_empty()).then_some(path)
}

/// 宽字符缓冲 → String（用于 TypedPaths 的 REG_SZ）。
fn wide_to_string(data: &[u8]) -> Option<String> {
    if data.is_empty() {
        return None;
    }
    let units: Vec<u16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    if units.is_empty() {
        return None;
    }
    let end = units.iter().position(|&c| c == 0).unwrap_or(units.len());
    let s = String::from_utf16_lossy(&units[..end]);
    (!s.is_empty()).then_some(s)
}

/// 完整校验 = 结构 + 存在性（pinned 补入等少量路径用，可承受逐条 stat）。
fn is_valid(path: &str) -> bool {
    global_recent::is_valid_local_path(path) && path_exists_cached(path)
}

/// 存在性缓存（60s TTL）：避免每次弹窗都同步 stat 网络盘阻塞主线程。
/// UNC 路径直接放行，点击时再二次校验。
static EXISTS_CACHE: LazyLock<Mutex<HashMap<String, (bool, u64)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn path_exists_cached(path: &str) -> bool {
    if path.starts_with("\\\\") {
        return true;
    }
    let now = config::now_secs();
    if let Ok(cache) = EXISTS_CACHE.lock()
        && let Some(&(ok, ts)) = cache.get(path)
        && now.saturating_sub(ts) < 60
    {
        return ok;
    }
    let ok = Path::new(path).exists();
    if let Ok(mut cache) = EXISTS_CACHE.lock() {
        cache.insert(path.to_string(), (ok, now));
    }
    ok
}

/// 数据源诊断（`--diag`）：输出各原始来源条数与最新样本，便于核对真实时间线。
pub fn diagnose() -> String {
    let now = config::now_secs();
    let mut lines = vec![format!("now={now}")];
    let t0 = std::time::Instant::now();

    let win = global_recent::open_explorer_windows();
    lines.push(format!(
        "[window] {} 条（{:.1}ms）",
        win.len(),
        t0.elapsed().as_secs_f64() * 1000.0
    ));
    for e in win.iter().take(5) {
        lines.push(format!(
            "  {}s前 z={} {}",
            now.saturating_sub(e.accessed),
            e.z_rank,
            e.path
        ));
    }

    let t1 = std::time::Instant::now();
    let cfg = Config::default();
    let window = collect_open_windows(&cfg);
    lines.push(format!(
        "[当前窗口] {} 条（{:.1}ms）",
        window.len(),
        t1.elapsed().as_secs_f64() * 1000.0
    ));
    let mru = cached_mru();
    lines.push(format!(
        "[MRU 后台缓存] {} 条（ready={}）",
        mru.len(),
        mru_cache_ready()
    ));
    for f in mru.iter().take(5) {
        lines.push(format!("  [{}] {}", f.source, f.path));
    }
    let hist = collect_program_history(None);
    lines.push(format!("[程序历史组(None)] {} 条", hist.len()));
    lines.join("\n")
}

/// 点击跳转发现失效时，立刻清掉存在性缓存。
pub fn invalidate_exists(path: &str) {
    if let Ok(mut cache) = EXISTS_CACHE.lock() {
        cache.remove(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dump_recent_folders() {
        let folders = load_recent_folders(&Config::default(), &UsageStore::default(), None);
        println!("共 {} 条（全局组 + 程序历史组）：", folders.len());
        for f in &folders {
            println!(
                "  [G{}][{}] {}  (accessed {})",
                f.group, f.source, f.path, f.accessed
            );
        }
        assert!(!folders.is_empty(), "本机应能读到至少一条全局记录");
    }

    #[test]
    fn rank_global_strict_timeline_layers() {
        let base = std::env::temp_dir().join("rfd_timeline_test");
        let fresh = base.join("just_opened");
        let older = base.join("already_open");
        let deep_mru = base.join("deep").join("a").join("b").join("c");
        let prog = base.join("program_history");
        for d in [&fresh, &older, &deep_mru, &prog] {
            std::fs::create_dir_all(d).unwrap();
        }
        let now = config::now_secs();
        let mk = |path: String,
                  accessed: u64,
                  source: &'static str,
                  group: u8,
                  tier: u8,
                  z_rank: usize|
         -> RecentFolder {
            RecentFolder {
                path,
                accessed,
                source,
                group,
                tier,
                z_rank,
                score: accessed as i64,
            }
        };
        let window = vec![
            mk(
                older.to_string_lossy().into_owned(),
                now,
                "window",
                GROUP_GLOBAL,
                TIER_WINDOW,
                3,
            ),
            mk(
                fresh.to_string_lossy().into_owned(),
                now,
                "window",
                GROUP_GLOBAL,
                TIER_WINDOW,
                0,
            ),
        ];
        let mru = vec![mk(
            deep_mru.to_string_lossy().into_owned(),
            u64::MAX - 2,
            "opensave",
            GROUP_GLOBAL,
            TIER_MRU,
            usize::MAX,
        )];
        let program = vec![mk(
            prog.to_string_lossy().into_owned(),
            u64::MAX - 3,
            "lastvisited",
            GROUP_PROGRAM,
            TIER_PROGRAM,
            usize::MAX,
        )];
        let out = rank_global(window, mru, program, &Config::default());
        let want = [fresh, older, deep_mru, prog];
        assert_eq!(out.len(), want.len(), "四层各留一条");
        for (got, expect) in out.iter().zip(want.iter()) {
            assert_eq!(
                got.path,
                expect.to_string_lossy(),
                "严格按时序层级排列，不受路径深度或假新时间影响"
            );
        }
        let _ = std::fs::remove_dir_all(base);
    }
}
