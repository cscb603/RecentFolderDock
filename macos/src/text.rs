//! 文本排版：路径中间省略（保住最后一级目录名）+ 主行尾截。
//!
//! 纯逻辑，测宽函数通过参数注入（真实实现用 AppKit，单测用假 measure）。
//! 规则来自白皮书 §9.3。

/// 在字符边界上取最长前缀，使 `measure(prefix) <= avail`。
fn fit_prefix_chars<'a>(s: &'a str, avail: f32, measure: &dyn Fn(&str) -> f32) -> &'a str {
    if measure(s) <= avail {
        return s;
    }
    let mut lo = 0usize; // 字符数
    let mut hi = s.chars().count();
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let end = s.char_indices().nth(mid).map(|(i, _)| i).unwrap_or(s.len());
        if measure(&s[..end]) <= avail {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let end = s.char_indices().nth(lo).map(|(i, _)| i).unwrap_or(s.len());
    &s[..end]
}

struct Comp {
    start: usize,
    end: usize,
}

/// 非空组件的字节区间（路径各段）。
fn components(path: &str) -> Vec<Comp> {
    let mut out = Vec::new();
    let bytes = path.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i] != b'/' {
            i += 1;
        }
        out.push(Comp { start, end: i });
    }
    out
}

/// 路径中间省略：头 35% + `…` + 尾 65%，尾段按「整段父目录」对齐，保住最后一级名称完整。
pub fn ellipsize_middle(path: &str, avail_px: f32, measure: &dyn Fn(&str) -> f32) -> String {
    if measure(path) <= avail_px {
        return path.to_string();
    }
    if avail_px <= 0.0 {
        return "…".to_string();
    }
    let ell = "…";
    let ell_w = measure(ell);
    let comps = components(path);
    if comps.is_empty() {
        return "…".to_string();
    }
    let last = &path[comps[comps.len() - 1].start..comps[comps.len() - 1].end];
    // 最后一级本身都放不下 → 退化为通用中省略（不保整段）
    if ell_w + measure(last) > avail_px {
        return generic_middle(path, avail_px, measure);
    }
    let absolute = path.starts_with('/');
    // 从最后一段开始向左纳入父目录（整段对齐到 '/'）
    let mut idx = comps.len() - 1;
    loop {
        if idx == 0 {
            break;
        }
        let cand_start = comps[idx - 1].start;
        if absolute {
            // 包含父目录前导 '/'
            let start = if cand_start == 0 { 0 } else { cand_start - 1 };
            let cand = &path[start..];
            if ell_w + measure(cand) <= avail_px {
                idx -= 1;
                continue;
            }
        } else {
            let cand = &path[cand_start..];
            if ell_w + measure(cand) <= avail_px {
                idx -= 1;
                continue;
            }
        }
        break;
    }
    let (tail, head_end) = if absolute {
        if idx == 0 {
            (path, 0usize)
        } else {
            let start = if comps[idx].start == 0 {
                0
            } else {
                comps[idx].start - 1
            };
            (&path[start..], start)
        }
    } else {
        let start = comps[idx].start;
        (&path[start..], start)
    };
    let avail_head = (avail_px - measure(tail) - ell_w).max(0.0);
    let head = fit_prefix_chars(&path[..head_end], avail_head, measure);
    let head = head.trim_end_matches('/');
    let out = format!("{head}{ell}{tail}");
    if measure(&out) <= avail_px {
        out
    } else {
        // 保险：再缩一格 head
        let head2 = fit_prefix_chars(head, (avail_head - measure("x")).max(0.0), measure);
        format!("{}{ell}{tail}", head2.trim_end_matches('/'))
    }
}

/// 通用中省略（无目录结构可对齐时）：保留头尾字符。
fn generic_middle(path: &str, avail_px: f32, measure: &dyn Fn(&str) -> f32) -> String {
    let ell = "…";
    let ell_w = measure(ell);
    if avail_px <= ell_w {
        return ell.to_string();
    }
    let chars: Vec<char> = path.chars().collect();
    let n = chars.len();
    if n <= 2 {
        return ell.to_string();
    }
    // 先按尾 65% 找最长可放下的后缀，再在剩余宽度里取头
    let mut best_tail = 0usize;
    let target_tail = ((n as f32 * 0.65).ceil() as usize).max(1);
    for t in (1..=target_tail.min(n - 1)).rev() {
        let tail: String = chars[n - t..].iter().collect();
        if ell_w + measure(&tail) <= avail_px {
            best_tail = t;
            break;
        }
    }
    if best_tail == 0 {
        // 连一个尾字符都放不下：按字符硬截
        let s: String = chars.iter().collect();
        let p = fit_prefix_chars(&s, (avail_px - ell_w).max(0.0), measure);
        return format!("{p}{ell}");
    }
    let tail: String = chars[n - best_tail..].iter().collect();
    let avail_head = (avail_px - ell_w - measure(&tail)).max(0.0);
    let head_all: String = chars[..n - best_tail].iter().collect();
    let head = fit_prefix_chars(&head_all, avail_head, measure);
    format!("{head}{ell}{tail}")
}

/// 单行尾截：放不下时保留前缀 + `…`（主行最后一级名称用）。
pub fn truncate_tail(s: &str, avail_px: f32, measure: &dyn Fn(&str) -> f32) -> String {
    if measure(s) <= avail_px {
        return s.to_string();
    }
    let ell = "…";
    let ell_w = measure(ell);
    if avail_px <= ell_w {
        return ell.to_string();
    }
    let p = fit_prefix_chars(s, avail_px - ell_w, measure);
    format!("{p}{ell}")
}

/// 去掉尾部 `/`（根 `/` 保留）。
pub fn strip_trailing_slash(p: &str) -> &str {
    if p.len() > 1 && p.ends_with('/') {
        p.trim_end_matches('/')
    } else {
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(s: &str) -> f32 {
        s.chars().count() as f32
    }

    #[test]
    fn passes_when_fits() {
        assert_eq!(
            ellipsize_middle("/Users/xtap/Documents/AI", 100.0, &m),
            "/Users/xtap/Documents/AI"
        );
        assert_eq!(truncate_tail("短名字", 10.0, &m), "短名字");
    }

    #[test]
    fn keeps_last_component_whole() {
        let p = "/Users/xtap/Documents/AI/arlink2-android-from-cloud/arlink2-android/share_page/朋友圈发布包";
        let out = ellipsize_middle(p, 24.0, &m);
        assert!(out.contains('…'), "{out}");
        assert!(out.ends_with("朋友圈发布包"), "{out}");
        assert!(m(&out) <= 24.0, "{out} w={}", m(&out));
    }

    #[test]
    fn aligns_to_separator() {
        let p = "/Users/xtap/Documents/AI/retouch-rs";
        let out = ellipsize_middle(p, 20.0, &m);
        // 尾段必须以 '/' 开头（对齐分隔符）
        let tail = out.split_once('…').unwrap().1;
        assert!(tail.starts_with('/'), "{out}");
        assert!(out.ends_with("retouch-rs"), "{out}");
        assert!(m(&out) <= 20.0, "{out}");
    }

    #[test]
    fn too_long_name_falls_back_to_middle() {
        let p = "/a/这是一个非常非常非常非常长的目录名字用来测试退化";
        let out = ellipsize_middle(p, 16.0, &m);
        assert!(out.contains('…'));
        assert!(m(&out) <= 16.0, "{out} w={}", m(&out));
    }

    #[test]
    fn root_and_short() {
        assert_eq!(ellipsize_middle("/", 10.0, &m), "/");
        assert_eq!(ellipsize_middle("/Users", 3.0, &m), "…rs");
        assert_eq!(truncate_tail("abcdefghij", 5.0, &m), "abcd…");
        assert_eq!(truncate_tail("abcdefghij", 1.0, &m), "…");
    }

    #[test]
    fn cjk_and_emoji_boundaries() {
        let p = "/Users/xtap/文档/👍👍👍👍👍👍";
        let out = ellipsize_middle(p, 12.0, &m);
        // 不切坏 emoji / 中文
        assert!(out.chars().count() <= 12, "{out}");
        assert!(out.contains("👍") || out.contains('…'));
    }

    #[test]
    fn trailing_slash_stripped() {
        assert_eq!(strip_trailing_slash("/a/b/"), "/a/b");
        assert_eq!(strip_trailing_slash("/"), "/");
        assert_eq!(strip_trailing_slash("/a/b"), "/a/b");
    }

    #[test]
    fn absolute_with_space_and_chinese() {
        let p = "/Users/xtap/Documents/AI/星TAP 极速搜索/src";
        let out = ellipsize_middle(p, 18.0, &m);
        assert!(out.ends_with("/src"), "{out}");
        assert!(m(&out) <= 18.0, "{out}");
    }
}
