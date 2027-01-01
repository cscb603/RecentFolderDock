//! MCP stdio 服务：`recentfolderdock --mcp`（JSON-RPC 2.0，行分隔，stdin/stdout）。
//!
//! 暴露工具（全部只依赖本机数据，不联网）：
//! list_recent_folders / get_status / get_stats / jump_to_folder / set_config /
//! pin_folder / unpin_folder / ban_folder / unban_folder / reset_state / render_panel_demo

use serde_json::{json, Value};
use std::io::{BufRead, Write};

pub fn serve() -> i32 {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                let resp = json!({"jsonrpc": "2.0", "id": Value::Null, "error": {"code": -32700, "message": format!("Parse error: {e}")}});
                let _ = writeln!(out, "{resp}");
                let _ = out.flush();
                continue;
            }
        };
        if let Some(resp) = handle(&req) {
            let _ = writeln!(out, "{resp}");
            let _ = out.flush();
        }
    }
    0
}

fn handle(req: &Value) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or(Value::Null);

    let result: Result<Value, (i64, String)> = match method {
        "initialize" => {
            let pv = params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("2024-11-05");
            Ok(json!({
                "protocolVersion": pv,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "recentfolderdock", "version": crate::cli::VERSION},
                "instructions": "最近文件夹快跳：分组列表（顶段全局时间线，最新打开在前；中段常用；末段各软件上次）。jump_to_folder 会对当前最前的系统文件对话框按 ⇧⌘G 并填入路径。"
            }))
        }
        "notifications/initialized" | "notifications/cancelled" | "notifications/progress" => {
            Ok(Value::Null)
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tool_defs()})),
        "resources/list" => Ok(json!({"resources": []})),
        "prompts/list" => Ok(json!({"prompts": []})),
        "tools/call" => {
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match call_tool(name, &args) {
                Ok(v) => {
                    let text = serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string());
                    Ok(json!({"content": [{"type": "text", "text": text}], "isError": false}))
                }
                Err(msg) => {
                    Ok(json!({"content": [{"type": "text", "text": msg}], "isError": true}))
                }
            }
        }
        other => Err((-32601, format!("Method not found: {other}"))),
    };

    // 通知（无 id）不回复
    let id = id?;
    Some(match result {
        Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": v}),
        Err((code, msg)) => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}})
        }
    })
}

fn tool_defs() -> Vec<Value> {
    vec![
        json!({
            "name": "list_recent_folders",
            "description": "列出分组候选：顶段「最近打开」= 全局时间线（按最后打开时间倒序，最多 6 条）；中段「常用」（置顶优先，再按近期频次与来源加权）；末段「各软件上次」（各 App/本工具各自上一次，不抢顶段）。总共 8–15 条。",
            "inputSchema": {
                "type": "object",
                "properties": {"app": {"type": "string", "description": "当前 App 的 bundle id（可选，仅作上下文透传，不影响全局排序）"}},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "get_status",
            "description": "自检：控制权限是否授权（macOS 27.3 系统与 App 保护覆盖，按目标 App 判断）、是否检测到系统文件对话框、配置/状态/数据源/单实例状态、热键是否可用。",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }),
        json!({
            "name": "get_stats",
            "description": "跳转统计：总次数、成功率、方式分布、平均耗时、Top 路径。",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }),
        json!({
            "name": "jump_to_folder",
            "description": "对当前最前的系统文件对话框执行「前往文件夹」跳转（按 ⇧⌘G → 填路径 → Return）。需要已授权控制对话框宿主 App（系统设置 → 隐私与安全性 → 系统与 App 保护覆盖）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "目标文件夹绝对路径，如 /Users/me/Downloads"},
                    "app": {"type": "string", "description": "计入统计时使用的 App bundle id（可选，默认取对话框宿主 App）"}
                },
                "required": ["path"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "set_config",
            "description": "修改配置项并落盘：enabled / auto_popup / auto_popup_apps_off / launch_at_login / hotkey / max_items(8..15) / collapse_after_ms / capsule_hide_after_ms / panel_width(300..420) / theme / confirm_clipboard_fallback",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "key": {"type": "string"},
                    "value": {"type": ["string", "number", "boolean"]}
                },
                "required": ["key", "value"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "pin_folder",
            "description": "置顶一个文件夹（进入「常用」段最前，带置顶标记）。",
            "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"], "additionalProperties": false}
        }),
        json!({
            "name": "unpin_folder",
            "description": "取消置顶。",
            "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"], "additionalProperties": false}
        }),
        json!({
            "name": "ban_folder",
            "description": "屏蔽一个文件夹（不再出现在列表里）。",
            "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"], "additionalProperties": false}
        }),
        json!({
            "name": "unban_folder",
            "description": "取消屏蔽。",
            "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"], "additionalProperties": false}
        }),
        json!({
            "name": "reset_state",
            "description": "清空跳转历史（state.json）。必须传 confirm=true。",
            "inputSchema": {
                "type": "object",
                "properties": {"confirm": {"type": "boolean"}},
                "required": ["confirm"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "render_panel_demo",
            "description": "返回面板渲染模型：分组分段、面板像素尺寸、计数（等同 --demo --json，只读，不弹面板）。",
            "inputSchema": {
                "type": "object",
                "properties": {"app": {"type": "string"}},
                "additionalProperties": false
            }
        }),
    ]
}

fn arg_str(args: &Value, key: &str) -> Option<String> {
    match args.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Bool(b)) => Some(b.to_string()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn call_tool(name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "list_recent_folders" => tool_list(arg_str(args, "app").as_deref()),
        "get_status" => Ok(tool_status()),
        "get_stats" => Ok(tool_stats()),
        "jump_to_folder" => tool_jump(args),
        "set_config" => tool_set_config(args),
        "pin_folder" | "unpin_folder" | "ban_folder" | "unban_folder" => tool_pin_ban(name, args),
        "reset_state" => tool_reset_state(args),
        "render_panel_demo" => Ok(crate::cli::demo_data(arg_str(args, "app").as_deref())),
        other => Err(format!("未知工具：{other}")),
    }
}

fn tool_list(app: Option<&str>) -> Result<Value, String> {
    let cfg = crate::config::Config::load();
    let st = crate::state::State::load();
    let now = now_secs();
    let rep = crate::sources::collect(&cfg, &st, now);
    let r = crate::rank::rank(rep.items, &cfg, &st, app, now);
    let items: Vec<Value> = r
        .items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            json!({
                "rank": i + 1,
                "section": it.section.as_str(),
                "section_label": it.section.label_cn(),
                "path": it.path,
                "name": it.name,
                "source": it.source.as_str(),
                "pinned": it.pinned,
                "score": if it.pinned { Value::Null } else { json!(it.score) },
            })
        })
        .collect();
    Ok(json!({
        "app": app,
        "max_items": cfg.max_items,
        "items": items,
        "counts": {"shown": r.items.len(), "pool": r.total_pool, "offline": rep.offline, "banned": r.banned_count},
    }))
}

fn tool_status() -> Value {
    let cfg = crate::config::Config::load();
    let st = crate::state::State::load();
    let now = now_secs();
    let rep = crate::sources::collect(&cfg, &st, now);
    let holder = crate::single_instance::InstanceLock::holder_pid(&crate::config::lock_path());
    let mut v = json!({
        "version": crate::cli::VERSION,
        "accessibility_trusted": crate::mac_ax_trusted(),
        "gui_running": holder > 0,
        "gui_pid": if holder > 0 { json!(holder) } else { Value::Null },
        "config_path": crate::config::config_path().display().to_string(),
        "state_path": crate::config::state_path().display().to_string(),
        "data_dir": crate::config::data_dir().display().to_string(),
        "config": cfg,
        "state": {"own_mru": st.own_mru.len(), "jumps": st.jumps.len()},
        "sources": rep.counts.iter().map(|(k, n)| json!({"source": k.as_str(), "count": n})).collect::<Vec<_>>(),
        "offline": rep.offline,
        "onboarding_ok": rep.items.is_empty() && rep.offline > 0,
    });
    #[cfg(target_os = "macos")]
    {
        let d = crate::mac::dialog::probe_dialog();
        v["dialog"] = d
            .map(|d| {
                json!({
                    "host_pid": d.host_pid, "host_bundle": d.host_bundle, "host_name": d.host_name,
                    "service_pid": d.service_pid,
                    "bounds": {"x": d.bounds.x, "y": d.bounds.y, "w": d.bounds.w, "h": d.bounds.h},
                })
            })
            .unwrap_or(Value::Null);
        v["launch_at_login"] = json!(crate::mac::launch::is_enabled());
        v["hotkey_parseable"] = json!(crate::mac::hotkey::HotkeySpec::parse(&cfg.hotkey).is_some());
    }
    v
}

fn tool_stats() -> Value {
    let now = now_secs();
    let st = crate::state::State::load();
    let s = st.summary(now);
    json!({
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
    })
}

#[cfg(target_os = "macos")]
fn tool_jump(args: &Value) -> Result<Value, String> {
    let raw = arg_str(args, "path").ok_or_else(|| "缺少 path 参数".to_string())?;
    let path = crate::sources::normalize_path(&crate::sources::expand_tilde(&raw));
    if !crate::sources::is_existing_dir(&path) {
        return Err(format!("目录不存在：{path}"));
    }
    let Some(d) = crate::mac::dialog::probe_dialog() else {
        return Err(
            "当前没有检测到系统文件对话框（请先在目标 App 里打开/保存/上传文件，让对话框处于最前）"
                .into(),
        );
    };
    if !crate::mac::ax::is_process_trusted_for(Some(&d.host_bundle)) {
        return Err(
            "未授权控制该 App：请在 系统设置 → 隐私与安全性 → 系统与 App 保护覆盖，为本程序添加并选择目标 App（随时/先询问）"
                .into(),
        );
    }
    let out = crate::mac::ax::jump(d.host_pid, d.service_pid, &path);
    let app_id = arg_str(args, "app").unwrap_or_else(|| d.host_bundle.clone());
    let mut st = crate::state::State::load();
    st.record_jump(&path, &app_id, out.ok, &out.method, out.dur_ms, now_secs());
    if let Err(e) = st.save() {
        crate::log::warn("state", &format!("写 state 失败：{e}"));
    }
    crate::log::info_extra(
        "jump",
        "mcp jump_to_folder",
        json!({"ok": out.ok, "method": out.method, "detail": out.detail, "dur_ms": out.dur_ms, "path": path}),
    );
    let data = json!({
        "ok": out.ok,
        "path": path,
        "method": out.method,
        "detail": out.detail,
        "dur_ms": out.dur_ms,
        "app": app_id,
        "dialog": {"host_pid": d.host_pid, "host_name": d.host_name, "host_bundle": d.host_bundle, "service_pid": d.service_pid},
    });
    if out.ok {
        Ok(data)
    } else {
        Err(format!(
            "跳转失败：{}（{}）\n{}",
            out.detail, out.method, data
        ))
    }
}

#[cfg(not(target_os = "macos"))]
fn tool_jump(_args: &Value) -> Result<Value, String> {
    Err("jump_to_folder 仅支持 macOS".into())
}

fn tool_set_config(args: &Value) -> Result<Value, String> {
    let key = arg_str(args, "key").ok_or_else(|| "缺少 key 参数".to_string())?;
    let value = arg_str(args, "value").ok_or_else(|| "缺少 value 参数".to_string())?;
    let mut cfg = crate::config::Config::load();
    cfg.set_key(&key, &value)?;
    #[cfg(target_os = "macos")]
    if key == "launch_at_login" {
        let want = cfg.launch_at_login;
        crate::mac::launch::set_enabled(want)?;
    }
    cfg.save().map_err(|e| format!("写配置失败：{e}"))?;
    crate::log::info("config", &format!("mcp set {key}={value}"));
    Ok(
        json!({"key": key, "value": value, "config_path": crate::config::config_path().display().to_string(), "config": cfg}),
    )
}

fn tool_pin_ban(name: &str, args: &Value) -> Result<Value, String> {
    let raw = arg_str(args, "path").ok_or_else(|| "缺少 path 参数".to_string())?;
    let path = crate::sources::normalize_path(&crate::sources::expand_tilde(&raw));
    let mut cfg = crate::config::Config::load();
    match name {
        "pin_folder" => cfg.pin(&path),
        "unpin_folder" => cfg.unpin(&path),
        "ban_folder" => cfg.ban(&path),
        _ => cfg.unban(&path),
    }
    cfg.save().map_err(|e| format!("写配置失败：{e}"))?;
    crate::log::info("config", &format!("mcp {name} {path}"));
    Ok(
        json!({"action": name, "path": path, "pinned": cfg.pinned.len(), "banned": cfg.banned.len()}),
    )
}

fn tool_reset_state(args: &Value) -> Result<Value, String> {
    let confirm = args
        .get("confirm")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !confirm {
        return Err("清空历史需要传 confirm=true".into());
    }
    let p = crate::config::state_path();
    match std::fs::remove_file(&p) {
        Ok(()) => Ok(json!({"removed": p.display().to_string()})),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({"removed": Value::Null})),
        Err(e) => Err(format!("删除失败：{e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialize_echoes_protocol_version() {
        let req = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}});
        let resp = handle(&req).unwrap();
        assert_eq!(resp["id"], 1);
        assert_eq!(resp["result"]["protocolVersion"], "2025-06-18");
        assert!(resp["result"]["capabilities"]["tools"].is_object());
    }

    #[test]
    fn notifications_get_no_reply() {
        let req = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        assert!(handle(&req).is_none());
    }

    #[test]
    fn tools_list_has_core_tools() {
        let req = json!({"jsonrpc":"2.0","id":2,"method":"tools/list"});
        let resp = handle(&req).unwrap();
        let names: Vec<&str> = resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        for want in [
            "list_recent_folders",
            "get_status",
            "get_stats",
            "jump_to_folder",
            "set_config",
            "pin_folder",
            "render_panel_demo",
        ] {
            assert!(names.contains(&want), "缺工具 {want}");
        }
    }

    #[test]
    fn tools_call_call_unknown_tool_is_tool_error() {
        let req = json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"nope","arguments":{}}});
        let resp = handle(&req).unwrap();
        assert_eq!(resp["result"]["isError"], true);
    }

    #[test]
    fn unknown_method_returns_method_not_found() {
        let req = json!({"jsonrpc":"2.0","id":4,"method":"bogus/method"});
        let resp = handle(&req).unwrap();
        assert_eq!(resp["error"]["code"], -32601);
    }

    #[test]
    fn set_config_rejects_bad_value() {
        let args = json!({"key": "max_items", "value": 99});
        assert!(tool_set_config(&args).is_err());
        let args = json!({"key": "nope", "value": "x"});
        assert!(tool_set_config(&args).is_err());
    }

    #[test]
    fn reset_state_needs_confirm() {
        let args = json!({"confirm": false});
        assert!(tool_reset_state(&args).is_err());
    }
}
