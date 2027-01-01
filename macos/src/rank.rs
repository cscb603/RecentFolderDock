//! 排序：全局时间线（顶段）+ 近期高频（中段）+ 各软件上次（末段）+ 置顶/屏蔽。
//!
//! 产品口径（2027-01-01 星大定调，二次细化）：
//! - **顶段 `Timeline`**：整台电脑的全局时间线，按「最后打开时间」倒序，最新在前；
//!   时间戳来自 Spotlight `kMDItemLastUsedDate`（真实全局记录）+ 本工具跳转记录。
//! - **中段 `Frequent`**：全局高频（7 天跳转次数 + 来源权重 + 时间衰减），置顶项排本段最前。
//! - **末段 `PerApp`**：各软件（含「本工具」）各自上一次的文件夹，只出现在末尾，
//!   绝不抢占顶段位置；已出现在上面两段的路径不重复出现。
//!
//! 公式：
//! ```text
//! score     = weight + 10*exp(-age_hours/72) + 2*ln(1+count_7d)      （条目展示分）
//! frequent  = 0.6*weight + 0.4*recency + 4*ln(1+count_7d)             （常用段排序分）
//! ```

use crate::config::Config;
use crate::sources::{normalize_key, RawItem, SourceKind};
use crate::state::State;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    /// 顶段：全局最近打开（时间线，最新在前）
    Timeline,
    /// 中段：全局近期高频
    Frequent,
    /// 末段：各软件（含本工具）各自上一次的文件夹
    PerApp,
}

impl Section {
    pub fn as_str(self) -> &'static str {
        match self {
            Section::Timeline => "timeline",
            Section::Frequent => "frequent",
            Section::PerApp => "per_app",
        }
    }
    pub fn label_cn(self) -> &'static str {
        match self {
            Section::Timeline => "最近打开",
            Section::Frequent => "常用",
            Section::PerApp => "各软件上次",
        }
    }
}

/// 顶段最多占的条数（max_items 足够时）。
pub const TIMELINE_SLOTS: usize = 6;

/// 顶段条数：15 条总长 → 6；8 条 → 5；更小就几乎全是时间线。
pub fn timeline_slots(max_items: usize) -> usize {
    if max_items >= 10 {
        TIMELINE_SLOTS.min(max_items.saturating_sub(1))
    } else if max_items >= 8 {
        5.min(max_items.saturating_sub(1))
    } else {
        max_items.max(1)
    }
}

/// 末段条数：只在列表够长时出现，保证顶段永远是主体。
pub fn per_app_slots(max_items: usize) -> usize {
    if max_items >= 12 {
        2
    } else if max_items >= 6 {
        1
    } else {
        0
    }
}

#[derive(Clone, Debug)]
pub struct RankedItem {
    pub path: String,
    pub name: String,
    pub score: f64,
    pub source: SourceKind,
    pub pinned: bool,
    pub ts: i64,
    pub section: Section,
}

#[derive(Clone, Debug, Default)]
pub struct RankResult {
    pub items: Vec<RankedItem>,
    /// 去重后、屏蔽过滤后的候选池大小。
    pub total_pool: usize,
    /// 被屏蔽的条数。
    pub banned_count: usize,
}

struct Merged {
    path: String,
    name: String,
    weight: i32,
    ts: i64,
    source: SourceKind,
}

pub fn recency_score(age_hours: f64) -> f64 {
    10.0 * (-age_hours.max(0.0) / 72.0).exp()
}

pub fn freq_score(count_7d: u64) -> f64 {
    2.0 * (1.0 + count_7d as f64).ln()
}

pub fn item_score(weight: i32, ts: i64, count_7d: u64, now: i64) -> f64 {
    let age_hours = (now - ts).max(0) as f64 / 3600.0;
    weight as f64 + recency_score(age_hours) + freq_score(count_7d)
}

/// 合并去重（同路径取最大权重、最新时间、按权重取展示路径），过滤屏蔽项。
fn merge(items: Vec<RawItem>, cfg: &Config) -> (Vec<Merged>, usize) {
    let mut map: BTreeMap<String, Merged> = BTreeMap::new();
    let mut banned = 0usize;
    for it in items {
        let key = normalize_key(&it.path);
        if cfg.is_banned(&key) || cfg.is_banned(&it.path) {
            banned += 1;
            continue;
        }
        match map.get_mut(&key) {
            Some(m) => {
                if it.weight > m.weight {
                    m.weight = it.weight;
                    m.path = it.path.clone();
                    m.source = it.source;
                }
                if it.ts_hint.unwrap_or(0) > m.ts {
                    m.ts = it.ts_hint.unwrap_or(0);
                }
                if m.name.is_empty() {
                    m.name = it.display_name.clone();
                }
            }
            None => {
                map.insert(
                    key,
                    Merged {
                        path: it.path,
                        name: it.display_name,
                        weight: it.weight,
                        ts: it.ts_hint.unwrap_or(0),
                        source: it.source,
                    },
                );
            }
        }
    }
    (map.into_values().collect(), banned)
}

/// 各软件「上次」候选：(时间, 来源标签, 路径)，按时间新→旧。
fn per_app_candidates(state: &State) -> Vec<(i64, String, String)> {
    let mut v: Vec<(i64, String, String)> = Vec::new();
    if let Some((path, e)) = state.own_mru.iter().max_by_key(|(_, e)| e.last_ts) {
        if !path.is_empty() && e.last_ts > 0 {
            v.push((e.last_ts, "本工具".to_string(), path.clone()));
        }
    }
    for (app, h) in &state.app_history {
        if !h.last_path.is_empty() {
            v.push((h.last_ts, app.clone(), h.last_path.clone()));
        }
    }
    v.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    v
}

pub fn rank(
    items: Vec<RawItem>,
    cfg: &Config,
    state: &State,
    _app: Option<&str>,
    now: i64,
) -> RankResult {
    let (merged, banned_count) = merge(items, cfg);
    let total_pool = merged.len();
    let max_items = cfg.max_items.max(1);
    let t_slots = timeline_slots(max_items);
    let p_slots = per_app_slots(max_items);

    // 置顶集合（按 order）
    let mut pinned_sorted = cfg.pinned.clone();
    pinned_sorted.sort_by_key(|p| p.order);
    let mut pinned_keys: Vec<(String, String)> = Vec::new(); // (key, path)
    for p in &pinned_sorted {
        let key = normalize_key(&p.path);
        if key.is_empty() || cfg.is_banned(&key) {
            continue;
        }
        if pinned_keys.iter().any(|(k, _)| *k == key) {
            continue;
        }
        pinned_keys.push((key, p.path.clone()));
    }
    let pinned_key_set: BTreeSet<String> = pinned_keys.iter().map(|(k, _)| k.clone()).collect();

    let by_key: BTreeMap<String, &Merged> =
        merged.iter().map(|m| (normalize_key(&m.path), m)).collect();

    // ---- 段 1：全局时间线（按最后打开时间倒序，取前 t_slots 条）----
    let mut by_time: Vec<&Merged> = merged
        .iter()
        .filter(|m| !pinned_key_set.contains(&normalize_key(&m.path)))
        .collect();
    by_time.sort_by(|a, b| b.ts.cmp(&a.ts).then_with(|| a.path.cmp(&b.path)));
    let timeline_sel: Vec<&Merged> = by_time.into_iter().take(t_slots).collect();

    let mut used: BTreeSet<String> = pinned_key_set.clone();
    let mut timeline_out: Vec<RankedItem> = Vec::with_capacity(timeline_sel.len());
    for m in timeline_sel {
        let key = normalize_key(&m.path);
        used.insert(key);
        let score = item_score(m.weight, m.ts, state.recent_jump_count(&m.path, now), now);
        timeline_out.push(RankedItem {
            path: m.path.clone(),
            name: m.name.clone(),
            score,
            source: m.source,
            pinned: false,
            ts: m.ts,
            section: Section::Timeline,
        });
    }

    // ---- 段 2：常用（置顶按 order 最前，其余按「高频分」排序）----
    let mut frequent_out: Vec<RankedItem> = Vec::new();
    for (key, path) in &pinned_keys {
        let (name, source) = match by_key.get(key) {
            Some(m) => (m.name.clone(), m.source),
            None => (crate::sources::display_name_of(path), SourceKind::Own),
        };
        frequent_out.push(RankedItem {
            path: path.clone(),
            name,
            score: f64::INFINITY,
            source,
            pinned: true,
            ts: 0,
            section: Section::Frequent,
        });
    }
    let mut rest: Vec<RankedItem> = merged
        .iter()
        .filter(|m| !used.contains(&normalize_key(&m.path)))
        .map(|m| {
            let count_7d = state.recent_jump_count(&m.path, now);
            let score = frequent_score(m.weight, m.ts, count_7d, now);
            RankedItem {
                path: m.path.clone(),
                name: m.name.clone(),
                score,
                source: m.source,
                pinned: false,
                ts: m.ts,
                section: Section::Frequent,
            }
        })
        .collect();
    rest.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.ts.cmp(&a.ts))
            .then_with(|| a.path.cmp(&b.path))
    });
    frequent_out.extend(rest);

    // ---- 先给常用段留位（末段名额固定预留），选出定稿的常用条目 ----
    let t_len = timeline_out.len();
    let reserve = p_slots.min(max_items.saturating_sub(t_len));
    let freq_keep_n = max_items.saturating_sub(t_len + reserve);
    let mut freq_iter = frequent_out.into_iter();
    let mut freq_kept: Vec<RankedItem> = Vec::new();
    for _ in 0..freq_keep_n {
        let Some(it) = freq_iter.next() else { break };
        used.insert(normalize_key(&it.path));
        freq_kept.push(it);
    }

    // ---- 段 3：各软件上次（只在末尾；不进上面两段，不重复）----
    let mut perapp_out: Vec<RankedItem> = Vec::new();
    if p_slots > 0 {
        for (ts, _app, path) in per_app_candidates(state) {
            if perapp_out.len() >= p_slots {
                break;
            }
            let key = normalize_key(&path);
            if key.is_empty() || cfg.is_banned(&key) || cfg.is_banned(&path) {
                continue;
            }
            if used.contains(&key) {
                continue;
            }
            let Some(m) = by_key.get(&key) else {
                continue; // 已离线/不在候选池里的不显示
            };
            used.insert(key);
            perapp_out.push(RankedItem {
                path: m.path.clone(),
                name: m.name.clone(),
                score: ts as f64,
                source: m.source,
                pinned: false,
                ts,
                section: Section::PerApp,
            });
        }
    }

    // ---- 拼装：时间线 + 常用（末段名额不足时补满）+ 各软件上次 ----
    let mut out: Vec<RankedItem> = timeline_out;
    out.extend(freq_kept);
    let target = max_items.saturating_sub(perapp_out.len());
    while out.len() < target {
        let Some(it) = freq_iter.next() else { break };
        let key = normalize_key(&it.path);
        if used.contains(&key) {
            continue;
        }
        used.insert(key);
        out.push(it);
    }
    out.extend(perapp_out);
    out.truncate(max_items);

    RankResult {
        items: out,
        total_pool,
        banned_count,
    }
}

/// 高频段的分数：全局频次为主、来源权重降半避免压倒频次、时间衰减弱加权。
pub fn frequent_score(weight: i32, ts: i64, count_7d: u64, now: i64) -> f64 {
    let age_hours = (now - ts).max(0) as f64 / 3600.0;
    0.6 * weight as f64 + 0.4 * recency_score(age_hours) + 4.0 * (1.0 + count_7d as f64).ln()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &str, w: i32, ts: i64, src: SourceKind) -> RawItem {
        RawItem {
            path: path.to_string(),
            display_name: crate::sources::display_name_of(path),
            ts_hint: Some(ts),
            source: src,
            weight: w,
            offline: false,
        }
    }

    #[test]
    fn timeline_first_then_frequent() {
        let cfg = Config::default();
        let st = State::default();
        let now = 1_000_000_000i64;
        let mut items = Vec::new();
        for k in 0..8 {
            items.push(item(
                &format!("/t{k}"),
                9,
                now - k * 60,
                SourceKind::PanelRecent,
            ));
        }
        for k in 0..8 {
            items.push(item(
                &format!("/f{k}"),
                9,
                now - 86400 * 5 - k * 60,
                SourceKind::FinderRecent,
            ));
        }
        let r = rank(items, &cfg, &st, None, now);
        let t = timeline_slots(cfg.max_items);
        assert!(t >= 5, "默认 15 条时顶段至少 5 条：{t}");
        assert_eq!(r.items.len(), 15);
        for (i, it) in r.items.iter().enumerate().take(t) {
            assert_eq!(it.section, Section::Timeline);
            assert_eq!(it.path, format!("/t{i}"), "时间线按时间倒序");
        }
        assert_eq!(r.items[t].section, Section::Frequent);
        assert!(r.items[t..].iter().all(|i| i.section == Section::Frequent));
        // 时间线里没有较旧的 /f*
        assert!(r.items[..t].iter().all(|i| !i.path.starts_with("/f")));
    }

    #[test]
    fn app_history_goes_to_tail_never_top() {
        let cfg = Config::default();
        let mut st = State::default();
        let now = 1_000_000_000i64;
        st.record_jump(
            "/hist_a",
            "com.apple.TextEdit",
            true,
            "ax_value",
            50,
            now - 10 * 86400 - 500,
        );
        st.record_jump(
            "/hist_b",
            "com.apple.Preview",
            true,
            "ax_value",
            50,
            now - 10 * 86400 - 400,
        );
        let mut items = Vec::new();
        for k in 0..20 {
            items.push(item(
                &format!("/n{k:02}"),
                9,
                now - k * 10,
                SourceKind::PanelRecent,
            ));
        }
        items.push(item(
            "/hist_a",
            5,
            now - 10 * 86400 - 500,
            SourceKind::FinderDest,
        ));
        items.push(item(
            "/hist_b",
            5,
            now - 10 * 86400 - 400,
            SourceKind::FinderDest,
        ));
        let r = rank(items, &cfg, &st, None, now);
        // 顶段全是 /n*，历史路径绝不抢头排
        let t = timeline_slots(cfg.max_items);
        assert!(r.items[..t].iter().all(|i| i.path.starts_with("/n")));
        let per: Vec<&RankedItem> = r
            .items
            .iter()
            .filter(|i| i.section == Section::PerApp)
            .collect();
        assert_eq!(per.len(), per_app_slots(cfg.max_items));
        assert_eq!(per[0].path, "/hist_b", "最近一次(本工具/Preview)应在最前");
        assert_eq!(per[1].path, "/hist_a");
        // 末段确实是最后两条
        let n = r.items.len();
        assert_eq!(r.items[n - 1].section, Section::PerApp);
        // 不重复
        for p in &per {
            assert_eq!(
                r.items.iter().filter(|i| i.path == p.path).count(),
                1,
                "{}",
                p.path
            );
        }
    }

    #[test]
    fn app_history_does_not_change_top_ranking() {
        let cfg = Config::default();
        let mut st = State::default();
        let now = 1_000_000_000i64;
        st.record_jump("/b", "com.apple.TextEdit", true, "ax_value", 50, now - 600);
        let mk = || {
            let mut v = Vec::new();
            for k in 0..8 {
                v.push(item(
                    &format!("/r{k}"),
                    10,
                    now - k * 30,
                    SourceKind::PanelRecent,
                ));
            }
            v.push(item("/a", 10, now - 86400, SourceKind::PanelRecent));
            v.push(item("/b", 6, now - 2 * 86400, SourceKind::FinderDest));
            v
        };
        let r1 = rank(mk(), &cfg, &st, Some("com.apple.TextEdit"), now);
        let r2 = rank(mk(), &cfg, &st, None, now);
        let top1: Vec<(&str, Section)> = r1
            .items
            .iter()
            .filter(|i| i.section != Section::PerApp)
            .map(|i| (i.path.as_str(), i.section))
            .collect();
        let top2: Vec<(&str, Section)> = r2
            .items
            .iter()
            .filter(|i| i.section != Section::PerApp)
            .map(|i| (i.path.as_str(), i.section))
            .collect();
        assert_eq!(top1, top2, "app 上下文不应改变全局排序");
    }

    #[test]
    fn frequent_score_prefers_high_freq_at_equal_weight() {
        let now = 1_000_000_000i64;
        let a = frequent_score(9, now - 7200, 6, now);
        let b = frequent_score(9, now - 7200, 0, now);
        assert!(a > b);
        let c = frequent_score(10, now, 0, now);
        let d = frequent_score(5, now, 0, now);
        assert!(c > d);
    }

    #[test]
    fn recency_decays() {
        assert!(recency_score(0.0) > recency_score(72.0));
        assert!((recency_score(0.0) - 10.0).abs() < 1e-9);
        assert!((recency_score(72.0) - 10.0 * (-1.0f64).exp()).abs() < 1e-9);
        assert!(recency_score(-5.0) <= 10.0);
    }

    #[test]
    fn dedupe_merges_max_weight_and_latest_ts() {
        let cfg = Config::default();
        let st = State::default();
        let now = 1_000_000_000i64;
        let items = vec![
            item("/Users/x/proj", 9, now - 7200, SourceKind::FinderRecent),
            item("/Users/x/proj/", 10, now - 3600, SourceKind::PanelRecent),
        ];
        let r = rank(items, &cfg, &st, None, now);
        assert_eq!(r.total_pool, 1);
        assert_eq!(r.items.len(), 1);
        assert_eq!(r.items[0].source, SourceKind::PanelRecent);
        assert_eq!(r.items[0].ts, now - 3600);
    }

    #[test]
    fn pinned_in_frequent_first_and_banned_removed() {
        let mut cfg = Config::default();
        cfg.pin("/zzz/pin");
        cfg.ban("/evil");
        cfg.max_items = 8;
        let st = State::default();
        let now = 1_000_000_000i64;
        let items = vec![
            item("/evil", 12, now, SourceKind::Own),
            item("/a", 10, now, SourceKind::PanelRecent),
            item("/old", 8, now - 86400, SourceKind::FinderRecent),
            item("/zzz/pin", 5, now - 2 * 86400, SourceKind::FinderDest),
        ];
        let r = rank(items, &cfg, &st, None, now);
        // 时间线：/a、/old
        assert_eq!(r.items[0].path, "/a");
        assert_eq!(r.items[1].path, "/old");
        // 置顶在常用段最前
        assert_eq!(r.items[2].path, "/zzz/pin");
        assert!(r.items[2].pinned);
        assert_eq!(r.items[2].section, Section::Frequent);
        assert!(r.items.iter().all(|i| i.path != "/evil"));
        assert_eq!(r.banned_count, 1);
        assert_eq!(r.total_pool, 3);
    }

    #[test]
    fn truncates_to_max_items() {
        let cfg = Config {
            max_items: 8,
            ..Config::default()
        };
        let st = State::default();
        let now = 1_000_000_000i64;
        let items: Vec<RawItem> = (0..20)
            .map(|i| {
                item(
                    &format!("/p{i:02}"),
                    10,
                    now - i * 60,
                    SourceKind::FinderRecent,
                )
            })
            .collect();
        let r = rank(items, &cfg, &st, None, now);
        assert_eq!(r.items.len(), 8);
        assert_eq!(r.total_pool, 20);
        assert_eq!(r.items[0].path, "/p00");
        assert_eq!(r.items[1].path, "/p01");
        let t = timeline_slots(8);
        assert_eq!(t, 5);
        assert_eq!(r.items[0].section, Section::Timeline);
        assert_eq!(r.items[t - 1].section, Section::Timeline);
        assert_eq!(r.items[t].section, Section::Frequent);
    }

    #[test]
    fn per_app_never_duplicates_frequent() {
        // 复现过的坑：某路径排在常用段截断线之外，却又被末段选中 —— 必须全局唯一
        let cfg = Config {
            max_items: 15,
            ..Config::default()
        };
        let st = {
            let mut st = State::default();
            let now = 1_000_000_000i64;
            let old = now - 30 * 86400;
            st.record_jump(
                "/old_a",
                "com.apple.TextEdit",
                true,
                "ax_value",
                50,
                old + 300,
            );
            st.record_jump(
                "/old_b",
                "com.apple.Preview",
                true,
                "ax_value",
                50,
                old + 100,
            );
            st
        };
        let now = 1_000_000_000i64;
        let mut items = Vec::new();
        for k in 0..20 {
            items.push(item(
                &format!("/n{k:02}"),
                9,
                now - k * 10,
                SourceKind::PanelRecent,
            ));
        }
        let old = now - 30 * 86400;
        items.push(item("/old_a", 5, old + 300, SourceKind::Own));
        items.push(item("/old_b", 5, old + 100, SourceKind::Own));
        let r = rank(items, &cfg, &st, None, now);
        for (i, a) in r.items.iter().enumerate() {
            for b in r.items.iter().skip(i + 1) {
                assert_ne!(a.path, b.path, "路径重复：{}", a.path);
            }
        }
        let per: Vec<&str> = r
            .items
            .iter()
            .filter(|i| i.section == Section::PerApp)
            .map(|i| i.path.as_str())
            .collect();
        assert_eq!(per, vec!["/old_a", "/old_b"]);
        assert_eq!(r.items.len(), 15);
    }

    #[test]
    fn deterministic_tiebreak() {
        let cfg = Config::default();
        let st = State::default();
        let now = 1_000_000_000i64;
        let items = vec![
            item("/b", 10, now, SourceKind::PanelRecent),
            item("/a", 10, now, SourceKind::PanelRecent),
        ];
        let r = rank(items, &cfg, &st, None, now);
        assert_eq!(r.items[0].path, "/a");
    }
}
