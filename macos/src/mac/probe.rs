//! P0 真机探针：`--probe ax|win|all`。
//! 输出 JSON（机器可读），用于诊断对话框识别与辅助功能聚焦链。

use super::{ax, dialog};
use serde_json::{json, Value};

fn ws_json(r: &dialog::WsRect) -> Value {
    json!({"x": r.x, "y": r.y, "w": r.w, "h": r.h})
}

fn dialog_json(d: &dialog::DialogInfo) -> Value {
    json!({
        "host_pid": d.host_pid,
        "host_bundle": d.host_bundle,
        "host_name": d.host_name,
        "service_pid": d.service_pid,
        "service_name": d.service_name,
        "title": d.title,
        "bounds": ws_json(&d.bounds),
    })
}

fn focus_json(p: &ax::FocusProbe) -> Value {
    json!({
        "trusted": p.trusted,
        "focused_role": p.focused_role,
        "focused_identifier": p.focused_identifier,
        "dialog_found": p.dialog_found,
        "in_goto": p.in_goto,
        "error": p.error,
        "chain": p.chain.iter().map(|n| json!({"role": n.role, "id": n.identifier, "subrole": n.subrole})).collect::<Vec<_>>(),
    })
}

pub fn build(kind: &str) -> Value {
    let trusted = ax::is_process_trusted();
    let fg = dialog::frontmost_app();
    let d = dialog::probe_dialog();
    let mut out = json!({
        "kind": kind,
        "trusted": trusted,
        "frontmost": fg.as_ref().map(|f| json!({"pid": f.pid, "bundle": f.bundle, "name": f.name, "exe": f.exe_path})),
        "dialog": d.as_ref().map(dialog_json),
    });
    let map = out.as_object_mut().unwrap();

    if kind == "ax" || kind == "all" {
        if let Some(f) = &fg {
            map.insert("ax_host".into(), focus_json(&ax::describe_focused(f.pid)));
        }
        if let Some(di) = &d {
            // 面板服务进程本身通常没有可查的 AX 树；查它只为确认/排错
            map.insert(
                "ax_service".into(),
                focus_json(&ax::describe_focused(di.service_pid)),
            );
        }
    }
    if kind == "win" || kind == "all" {
        let wins: Vec<Value> = dialog::list_layer0_windows(8)
            .iter()
            .map(|w| {
                json!({
                    "owner": w.owner,
                    "pid": w.pid,
                    "layer": w.layer,
                    "number": w.number,
                    "title": w.title,
                    "bounds": ws_json(&w.bounds),
                })
            })
            .collect();
        map.insert("windows".into(), Value::Array(wins));
    }
    out
}

pub fn run(kind: &str) -> i32 {
    let k = match kind {
        "ax" | "win" | "all" => kind,
        "dialog" => {
            let d = dialog::probe_dialog();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({"dialog": d.as_ref().map(dialog_json)}))
                    .unwrap_or_default()
            );
            return 0;
        }
        other => {
            eprintln!("未知探针 {other}（可用：ax | win | all | dialog）");
            return 1;
        }
    };
    let v = build(k);
    println!(
        "{}",
        serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string())
    );
    0
}
