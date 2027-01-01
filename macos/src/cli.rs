//! CLI 命令实现（同一二进制；不占单实例锁）。
//!
//! 统一信封（`--json`）：`{"ok":true,"data":{…},"error":null}` /
//! `{"ok":false,"data":null,"error":{"code":"…","message":"…"}}`
//! 退出码：0 成功；1 失败。

use serde_json::{json, Value};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn usage() -> String {
    format!(
        "\
最近文件夹快跳 (recentfolderdock) {VERSION}

用法：
  recentfolderdock                    启动菜单栏常驻程序（无参数）
  recentfolderdock --check [--json]   自检（权限/数据源/配置/锁/热键）
  recentfolderdock --list [--json] [--app <bundle_id>]   列出当前排序候选
  recentfolderdock --stats [--json]   跳转统计
  recentfolderdock --set key=value    修改配置项
  recentfolderdock --pin <path>       置顶文件夹
  recentfolderdock --unpin <path>     取消置顶
  recentfolderdock --ban <path>       屏蔽文件夹
  recentfolderdock --unban <path>     取消屏蔽
  recentfolderdock --reset-state --yes   清空跳转历史
  recentfolderdock --jump <path> [--app <bundle>] [--json]   直接对当前系统文件对话框执行跳转（AI 可调用）
  recentfolderdock --demo [--app <bundle>] [--json]          打印面板渲染模型（分组列表，只读）
  recentfolderdock --mcp                     MCP stdio 服务（AI 直接调用全部功能）
  recentfolderdock --probe <ax|win|dialog|all>   P0 真机探针（开发用）
  recentfolderdock --help / --version"
    )
}

pub struct CliEnv {
    pub json: bool,
}

fn envelope_ok(data: Value) -> String {
    json!({"ok": true, "data": data, "error": Value::Null}).to_string()
}

fn envelope_err(code: &str, message: &str) -> String {
    json!({"ok": false, "data": Value::Null, "error": {"code": code, "message": message}})
        .to_string()
}

fn fail(env: &CliEnv, code: &str, msg: &str) -> i32 {
    if env.json {
        println!("{}", envelope_err(code, msg));
    } else {
        eprintln!("错误：{msg}（{code}）");
    }
    1
}

fn ok(env: &CliEnv, data: Value, human: String) -> i32 {
    if env.json {
        println!("{}", envelope_ok(data));
    } else {
        println!("{human}");
    }
    0
}

/// 解析 `--flag value` 形式取下一个参数。
fn next_value(args: &[String], i: &mut usize) -> Option<String> {
    if *i + 1 < args.len() {
        *i += 1;
        Some(args[*i].clone())
    } else {
        None
    }
}

pub fn run_cli(args: &[String]) -> i32 {
    let env = CliEnv {
        json: args.iter().any(|a| a == "--json"),
    };
    let cmd = args[0].as_str();
    match cmd {
        "--help" | "-h" => {
            println!("{}", usage());
            0
        }
        "--version" | "-V" => {
            println!("recentfolderdock {VERSION}");
            0
        }
        "--check" => cmd_check(&env),
        "--list" => cmd_list(args, &env),
        "--stats" => cmd_stats(&env),
        "--set" => match args.get(1) {
            Some(kv) => cmd_set(&env, kv),
            None => fail(&env, "missing_arg", "--set 需要 key=value 参数"),
        },
        "--pin" | "--unpin" | "--ban" | "--unban" => match args.get(1) {
            Some(path) => cmd_pin_ban(&env, cmd, path),
            None => fail(&env, "missing_arg", &format!("{cmd} 需要 <path> 参数")),
        },
        "--reset-state" => {
            let yes = args.iter().any(|a| a == "--yes");
            cmd_reset_state(&env, yes)
        }
        "--jump" => cmd_jump(args, &env),
        "--demo" => cmd_demo(args, &env),
        "--mcp" => crate::mcp::serve(),
        #[cfg(target_os = "macos")]
        "--probe" => {
            let kind = args.get(1).map(|s| s.as_str()).unwrap_or("all");
            crate::mac::probe::run(kind)
        }
        other => fail(
            &env,
            "unknown_command",
            &format!("未知命令 {other}（--help 看用法）"),
        ),
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn cmd_check(env: &CliEnv) -> i32 {
    let mut items: Vec<Value> = Vec::new();
    let mut all_ok = true;
    let mut add = |name: &str, ok: bool, detail: String, critical: bool| {
        if critical && !ok {
            all_ok = false;
        }
        items.push(json!({"name": name, "ok": ok, "detail": detail}));
    };

    // 版本 / 系统
    let os_ver = std::process::Command::new("sw_vers")
        .arg("-productVersion")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "未知".into());
    let arch = std::env::consts::ARCH;
    add("system", true, format!("macOS {os_ver} ({arch})"), false);

    // 版本 + bundle 路径
    let exe = std::env::current_exe().ok();
    let in_bundle = exe
        .as_ref()
        .map(|p| p.to_string_lossy().contains(".app/Contents/MacOS/"))
        .unwrap_or(false);
    add(
        "bundle",
        true,
        format!(
            "v{VERSION} · {} · {}",
            exe.as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            if in_bundle {
                "在 .app 内"
            } else {
                "独立二进制（开发态）"
            }
        ),
        false,
    );

    #[cfg(target_os = "macos")]
    let dlg_probe = crate::mac::dialog::probe_dialog();

    // 控制权限（macOS 27.3：系统与 App 保护覆盖，按目标 App 授予）
    #[cfg(target_os = "macos")]
    {
        let global = crate::mac::ax::is_process_trusted_for(None);
        let target = dlg_probe.as_ref().map(|d| {
            (
                d.host_bundle.as_str(),
                crate::mac::ax::is_process_trusted_for(Some(&d.host_bundle)),
            )
        });
        let ok = target.map(|(_, v)| v).unwrap_or(global);
        let detail = match target {
            Some((b, true)) => format!("已授权控制「{b}」"),
            Some((b, false)) => format!(
                "未授权控制「{b}」· 到 系统设置 → 隐私与安全性 → 系统与 App 保护覆盖 添加并选中"
            ),
            None if global => "已获整机授权（系统与 App 保护覆盖）".into(),
            None => "未获整机授权 · 自动识别可用，一键跳转将降级为复制路径（入口：系统设置 → 隐私与安全性 → 系统与 App 保护覆盖）".into(),
        };
        add("accessibility", ok, detail, false);
    }

    // 配置
    let cfg = crate::config::Config::load();
    let cfg_path = crate::config::config_path();
    add(
        "config",
        true,
        format!(
            "{} · max_items={} hotkey={} auto_popup={}",
            cfg_path.display(),
            cfg.max_items,
            cfg.hotkey,
            cfg.auto_popup
        ),
        false,
    );

    // 状态
    let state = crate::state::State::load();
    let state_size = std::fs::metadata(crate::config::state_path())
        .map(|m| m.len())
        .unwrap_or(0);
    add(
        "state",
        true,
        format!(
            "{} bytes · own_mru={} jumps={}",
            state_size,
            state.own_mru.len(),
            state.jumps.len()
        ),
        false,
    );

    // 数据源
    let rep = crate::sources::collect(&cfg, &state, now_secs());
    let detail = rep
        .counts
        .iter()
        .map(|(k, n)| format!("{}={}", k.as_str(), n))
        .collect::<Vec<_>>()
        .join(" ");
    let src_ok = !rep.items.is_empty() || rep.offline > 0;
    add(
        "sources",
        src_ok,
        format!(
            "{} · 可用 {} 条，跳过 {} 条离线/不存在",
            detail,
            rep.items.len(),
            rep.offline
        ),
        false,
    );

    // 单实例锁
    let holder = crate::single_instance::InstanceLock::holder_pid(&crate::config::lock_path());
    let lock_detail = if holder > 0 {
        format!("占用中 pid={holder}")
    } else if holder == 0 {
        "未占用".into()
    } else {
        "占用中（pid 不可读）".into()
    };
    add("instance_lock", true, lock_detail, false);

    // 热键（不在此注册全局热键：已有运行实例会占用，自检只验配置有效性）
    #[cfg(target_os = "macos")]
    {
        let hk_ok = crate::mac::hotkey::HotkeySpec::parse(&cfg.hotkey).is_some();
        let hk_detail = if holder > 0 {
            format!("{} · 已在运行实例中生效", cfg.hotkey)
        } else if hk_ok {
            format!("{} 配置有效（启动 GUI 时注册）", cfg.hotkey)
        } else {
            format!("{} 无法解析", cfg.hotkey)
        };
        add("hotkey", hk_ok, hk_detail, false);
        add(
            "dialog",
            dlg_probe.is_some(),
            dlg_probe
                .as_ref()
                .map(|x| format!("{} · 标题「{}」", x.host_name, x.title))
                .unwrap_or_else(|| "当前最前无文件选择窗口".into()),
            false,
        );
        add(
            "launch_at_login",
            true,
            if crate::mac::launch::is_enabled() {
                "已安装登录项（LaunchAgent）".into()
            } else {
                "未安装登录项（可选）".into()
            },
            false,
        );
    }

    let data = json!({"ok": all_ok, "version": VERSION, "items": items});
    if env.json {
        println!(
            "{}",
            json!({"ok": all_ok, "data": data, "error": Value::Null})
        );
    } else {
        println!("最近文件夹快跳 v{VERSION} 自检");
        for it in &items {
            let mark = if it["ok"].as_bool().unwrap_or(false) {
                "✓"
            } else {
                "✗"
            };
            println!(
                "  [{}] {:<14} {}",
                mark,
                it["name"].as_str().unwrap_or(""),
                it["detail"].as_str().unwrap_or("")
            );
        }
        println!(
            "{}",
            if all_ok {
                "结论：全部通过"
            } else {
                "结论：有失败项"
            }
        );
    }
    if all_ok {
        0
    } else {
        1
    }
}

fn cmd_list(args: &[String], env: &CliEnv) -> i32 {
    let mut app: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--app" {
            app = next_value(args, &mut i);
        }
        i += 1;
    }
    let cfg = crate::config::Config::load();
    let state = crate::state::State::load();
    let now = now_secs();
    let rep = crate::sources::collect(&cfg, &state, now);
    let r = crate::rank::rank(rep.items, &cfg, &state, app.as_deref(), now);
    let rows: Vec<Value> = r
        .items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            json!({
                "rank": i + 1,
                "path": it.path,
                "name": it.name,
                "score": if it.pinned { Value::Null } else { json!(it.score) },
                "source": it.source.as_str(),
                "pinned": it.pinned,
                "ts": it.ts
            })
        })
        .collect();
    let data = json!({
        "app": app,
        "items": rows,
        "total_pool": r.total_pool,
        "offline": rep.offline,
        "banned": r.banned_count,
        "max_items": cfg.max_items,
        "sources": rep.counts.iter().map(|(k, n)| json!({"source": k.as_str(), "count": n, "label": k.label_cn()})).collect::<Vec<_>>(),
        "offline_detail": rep.offline_detail.iter().map(|(k, n)| json!({"source": k.as_str(), "count": n})).collect::<Vec<_>>(),
    });
    if env.json {
        return ok(env, data, String::new());
    }
    let mut human = String::new();
    human.push_str(&format!(
        "候选 {} 条（池 {} 条，离线跳过 {} 条）上限 {}\n",
        r.items.len(),
        r.total_pool,
        rep.offline,
        cfg.max_items
    ));
    for it in &r.items {
        let pin = if it.pinned { " [置顶]" } else { "" };
        let score = if it.pinned {
            "  inf ".to_string()
        } else {
            format!("{:6.2}", it.score)
        };
        human.push_str(&format!(
            "{:>2}. {} {:<13} {}{}\n",
            r.items.iter().position(|x| x.path == it.path).unwrap() + 1,
            score,
            it.source.as_str(),
            it.path,
            pin
        ));
    }
    if r.items.is_empty() {
        human.push_str("（空）\n");
    }
    let src_line = rep
        .counts
        .iter()
        .map(|(k, n)| format!("{}={}", k.as_str(), n))
        .collect::<Vec<_>>()
        .join(" ");
    human.push_str(&format!("数据源：{src_line}\n"));
    ok(env, data, human.trim_end().to_string())
}

fn cmd_stats(env: &CliEnv) -> i32 {
    let now = now_secs();
    let state = crate::state::State::load();
    let s = state.summary(now);
    let cfg = crate::config::Config::load();
    let rep = crate::sources::collect(&cfg, &state, now);
    let data = json!({
        "total": s.total,
        "ok": s.ok,
        "success_rate": s.success_rate,
        "by_method": s.by_method,
        "by_app": s.by_app,
        "avg_dur_ms": s.avg_dur_ms,
        "top_paths": s.top_paths.iter().map(|(p, n)| json!({"path": p, "count": n})).collect::<Vec<_>>(),
        "last_7d": s.last_7d,
        "own_mru": s.own_mru_count,
        "apps": s.app_count,
        "sources": rep.counts.iter().map(|(k, n)| json!({"source": k.as_str(), "count": n})).collect::<Vec<_>>(),
        "offline": rep.offline,
    });
    if env.json {
        return ok(env, data, String::new());
    }
    let mut human = String::new();
    human.push_str(&format!(
        "总跳转 {} 次（成功 {}，成功率 {:.0}%），近 7 天 {}\n",
        s.total,
        s.ok,
        s.success_rate * 100.0,
        s.last_7d
    ));
    human.push_str(&format!(
        "平均耗时 {} ms · 记录路径 {} 条 · 记住的 App {}\n",
        s.avg_dur_ms, s.own_mru_count, s.app_count
    ));
    human.push_str("方式分布：");
    human.push_str(
        &s.by_method
            .iter()
            .map(|(k, n)| format!("{k}={n}"))
            .collect::<Vec<_>>()
            .join(" "),
    );
    human.push('\n');
    human.push_str("Top 路径：\n");
    for (p, n) in &s.top_paths {
        human.push_str(&format!("  {:>3}× {}\n", n, p));
    }
    let src_line = rep
        .counts
        .iter()
        .map(|(k, n)| format!("{}={}", k.as_str(), n))
        .collect::<Vec<_>>()
        .join(" ");
    human.push_str(&format!("数据源：{src_line}（离线跳过 {}）", rep.offline));
    ok(env, data, human)
}

fn cmd_set(env: &CliEnv, kv: &str) -> i32 {
    let Some((k, v)) = kv.split_once('=') else {
        return fail(env, "bad_arg", "--set 需要 key=value 形式");
    };
    let mut cfg = crate::config::Config::load();
    if let Err(e) = cfg.set_key(k.trim(), v) {
        return fail(env, "bad_value", &e);
    }
    if let Err(e) = cfg.save() {
        return fail(env, "io_error", &format!("写配置失败：{e}"));
    }
    crate::log::info("config", &format!("--set {k}={v}"));
    ok(
        env,
        json!({"key": k.trim(), "value": v, "config": crate::config::config_path()}),
        format!("已设置 {k} = {v}"),
    )
}

fn cmd_pin_ban(env: &CliEnv, cmd: &str, path: &str) -> i32 {
    let mut cfg = crate::config::Config::load();
    let normalized = crate::sources::normalize_path(path);
    match cmd {
        "--pin" => cfg.pin(&normalized),
        "--unpin" => cfg.unpin(&normalized),
        "--ban" => cfg.ban(&normalized),
        "--unban" => cfg.unban(&normalized),
        _ => unreachable!(),
    }
    if let Err(e) = cfg.save() {
        return fail(env, "io_error", &format!("写配置失败：{e}"));
    }
    crate::log::info("config", &format!("{cmd} {normalized}"));
    let human = match cmd {
        "--pin" => format!("已置顶 {normalized}"),
        "--unpin" => format!("已取消置顶 {normalized}"),
        "--ban" => format!("已屏蔽 {normalized}"),
        _ => format!("已取消屏蔽 {normalized}"),
    };
    ok(
        env,
        json!({"action": cmd, "path": normalized, "pinned": cfg.pinned.len(), "banned": cfg.banned.len()}),
        human,
    )
}

fn cmd_reset_state(env: &CliEnv, yes: bool) -> i32 {
    if !yes {
        return fail(env, "need_confirm", "清空历史需要加 --yes 确认");
    }
    let p = crate::config::state_path();
    match std::fs::remove_file(&p) {
        Ok(()) => ok(
            env,
            json!({"removed": p}),
            format!("已删除 {}", p.display()),
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => ok(
            env,
            json!({"removed": Value::Null}),
            "状态文件不存在，无需清理".into(),
        ),
        Err(e) => fail(env, "io_error", &format!("删除失败：{e}")),
    }
}

// ---------------------------------------------------------------------------
// --jump / --demo：AI 可直接调用的动作接口
// ---------------------------------------------------------------------------

fn flag_value(args: &[String], name: &str) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        if args[i] == name {
            return next_value(args, &mut i);
        }
        i += 1;
    }
    None
}

fn cmd_jump(args: &[String], env: &CliEnv) -> i32 {
    // 第一个非 flag 参数即 path
    let mut path_raw: Option<String> = None;
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--json" => {}
            "--app" => {
                let _ = next_value(args, &mut i);
            }
            v if v.starts_with("--") => return fail(env, "bad_arg", &format!("未知参数 {v}")),
            v => {
                if path_raw.is_none() {
                    path_raw = Some(v.to_string());
                } else {
                    return fail(env, "bad_arg", &format!("多余的参数 {v}"));
                }
            }
        }
        i += 1;
    }
    let Some(raw) = path_raw else {
        return fail(env, "missing_arg", "--jump 需要 <path> 参数");
    };
    let app = flag_value(args, "--app");
    let path = crate::sources::normalize_path(&crate::sources::expand_tilde(&raw));
    if !crate::sources::is_existing_dir(&path) {
        return fail(env, "bad_path", &format!("目录不存在：{path}"));
    }

    #[cfg(target_os = "macos")]
    {
        let Some(d) = crate::mac::dialog::probe_dialog() else {
            return fail(
                env,
                "no_dialog",
                "当前没有检测到系统文件对话框：请先在目标 App 里打开/保存/上传文件，让对话框处于最前",
            );
        };
        if !crate::mac::ax::is_process_trusted_for(Some(&d.host_bundle)) {
            return fail(
                env,
                "ax_not_trusted",
                "未授权控制该 App：请到 系统设置 → 隐私与安全性 → 系统与 App 保护覆盖，为本程序添加并选择目标 App（随时/先询问）",
            );
        }
        let out = crate::mac::ax::jump(d.host_pid, d.service_pid, &path);
        let now = now_secs();
        let app_id = app.clone().unwrap_or_else(|| d.host_bundle.clone());
        let mut st = crate::state::State::load();
        st.record_jump(&path, &app_id, out.ok, &out.method, out.dur_ms, now);
        if let Err(e) = st.save() {
            crate::log::warn("state", &format!("写 state 失败：{e}"));
        }
        crate::log::info_extra(
            "jump",
            "--jump 执行",
            json!({"ok": out.ok, "method": out.method, "detail": out.detail, "dur_ms": out.dur_ms, "path": path}),
        );
        let data = json!({
            "ok": out.ok,
            "path": path,
            "method": out.method,
            "detail": out.detail,
            "dur_ms": out.dur_ms,
            "app": app_id,
            "dialog": {
                "host_pid": d.host_pid,
                "host_name": d.host_name,
                "host_bundle": d.host_bundle,
                "service_pid": d.service_pid,
            },
        });
        if out.ok {
            ok(
                env,
                data,
                format!("已跳转到 {}（{}，{} ms）", path, out.method, out.dur_ms),
            )
        } else {
            if env.json {
                println!(
                    "{}",
                    json!({"ok": false, "data": data, "error": {"code": out.detail, "message": format!("跳转失败：{}", out.detail)}})
                );
            } else {
                eprintln!("跳转失败：{}（{}）", out.detail, out.method);
            }
            1
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, path, env);
        fail(env, "unsupported", "--jump 仅支持 macOS")
    }
}

/// 面板渲染模型（`--demo` 与 MCP `render_panel_demo` 共用，只读）。
pub fn demo_data(app: Option<&str>) -> Value {
    let app = app.map(|s| s.to_string());
    let cfg = crate::config::Config::load();
    let st = crate::state::State::load();
    let now = now_secs();
    let rep = crate::sources::collect(&cfg, &st, now);
    let r = crate::rank::rank(rep.items, &cfg, &st, app.as_deref(), now);

    // 分组（与面板绘制同源的排序结果）
    let mut sections: Vec<Value> = Vec::new();
    let mut cur: Option<crate::rank::Section> = None;
    let mut buf: Vec<Value> = Vec::new();
    for (i, it) in r.items.iter().enumerate() {
        if cur != Some(it.section) {
            if let Some(c) = cur.take() {
                sections.push(json!({"section": c.as_str(), "label": c.label_cn(), "items": buf}));
                buf = Vec::new();
            }
            cur = Some(it.section);
        }
        buf.push(json!({
            "rank": i + 1,
            "path": it.path,
            "name": it.name,
            "source": it.source.as_str(),
            "pinned": it.pinned,
            "score": if it.pinned { Value::Null } else { json!(it.score) },
        }));
    }
    if let Some(c) = cur {
        sections.push(json!({"section": c.as_str(), "label": c.label_cn(), "items": buf}));
    }

    // 面板几何（复用 UI 布局计算，仅 macOS）
    let panel = {
        #[cfg(target_os = "macos")]
        {
            let mut ui = crate::mac::ui::UiState::new();
            ui.mode = crate::mac::ui::Mode::List;
            ui.items = r.items.clone();
            ui.total_pool = r.total_pool;
            ui.offline = rep.offline;
            ui.ax_trusted = crate::mac::ax::is_process_trusted();
            ui.panel_w = cfg.panel_width;
            let l = ui.view_layout(std::time::Instant::now());
            json!({
                "w": l.w, "h": l.h, "banner": l.banner, "content_top": l.content_top,
                "content_view_h": l.content_view_h, "max_scroll": l.max_scroll,
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            Value::Null
        }
    };

    let data = json!({
        "app": app,
        "max_items": cfg.max_items,
        "collapse_after_ms": cfg.collapse_after_ms,
        "capsule_hide_after_ms": cfg.capsule_hide_after_ms,
        "panel": panel,
        "sections": sections,
        "counts": {
            "shown": r.items.len(),
            "pool": r.total_pool,
            "offline": rep.offline,
            "banned": r.banned_count,
        },
        "sources": rep.counts.iter().map(|(k, n)| json!({"source": k.as_str(), "count": n})).collect::<Vec<_>>(),
    });

    data
}

fn cmd_demo(args: &[String], env: &CliEnv) -> i32 {
    let app = flag_value(args, "--app");
    let data = demo_data(app.as_deref());

    if env.json {
        return ok(env, data, String::new());
    }
    let mut h = String::new();
    let sections = data["sections"].as_array().cloned().unwrap_or_default();
    h.push_str(&format!(
        "╭─ 最近文件夹 {:>5}/{:<3} ╮\n",
        data["counts"]["shown"].as_u64().unwrap_or(0),
        data["counts"]["pool"].as_u64().unwrap_or(0)
    ));
    if !crate::mac_ax_trusted() {
        h.push_str("│ ⚠ 未授权控制权限 · 点击打开系统设置 │\n");
    }
    for sec in &sections {
        h.push_str(&format!("├─ {} ─┤\n", sec["label"].as_str().unwrap_or("")));
        for it in sec["items"].as_array().unwrap() {
            let pin = if it["pinned"].as_bool().unwrap_or(false) {
                " [置顶]"
            } else {
                ""
            };
            h.push_str(&format!(
                "│ {:>2}. {}{}\n│     {}\n",
                it["rank"],
                it["name"].as_str().unwrap_or(""),
                pin,
                it["path"].as_str().unwrap_or("")
            ));
        }
    }
    h.push_str(&format!(
        "╰─ 离线跳过 {} · 屏蔽 {} ╯",
        data["counts"]["offline"].as_u64().unwrap_or(0),
        data["counts"]["banned"].as_u64().unwrap_or(0)
    ));
    ok(env, data, h)
}
