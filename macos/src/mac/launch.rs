//! 登录自启：`~/Library/LaunchAgents/com.startap.recentfolderdock.plist` + `launchctl`。
//!
//! 选型说明：ad-hoc 签名、可放任意目录的 app 用 `SMAppService.mainApp` 常因位置/签名被拒，
//! LaunchAgent 方案在 macOS 12–26 行为一致且可被 `launchctl` 直接验证；不设 KeepAlive，
//! 这样菜单「退出」能真正退出、不复活（见白皮书 §10.3）。

use std::path::PathBuf;
use std::process::Command;

pub const LABEL: &str = "com.startap.recentfolderdock";

pub fn plist_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home)
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist"))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn plist_xml(exe: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
    <key>Label</key>\n\
    <string>{label}</string>\n\
    <key>ProgramArguments</key>\n\
    <array>\n\
        <string>{exe}</string>\n\
    </array>\n\
    <key>RunAtLoad</key>\n\
    <true/>\n\
    <key>ProcessType</key>\n\
    <string>Interactive</string>\n\
    <key>LimitLoadToSessionType</key>\n\
    <string>Aqua</string>\n\
    <key>StandardOutPath</key>\n\
    <string>/tmp/recentfolderdock.launchd.out.log</string>\n\
    <key>StandardErrorPath</key>\n\
    <string>/tmp/recentfolderdock.launchd.err.log</string>\n\
</dict>\n\
</plist>\n",
        label = LABEL,
        exe = xml_escape(exe),
    )
}

/// 当前是否已安装登录项（以 plist 文件为准；真实是否加载看 `launchctl print`）。
pub fn is_enabled() -> bool {
    plist_path().is_file()
}

fn uid() -> u32 {
    unsafe { libc::getuid() }
}

/// 开启/关闭登录自启。失败返回中文原因（调用方回滚勾选）。
pub fn set_enabled(on: bool) -> Result<(), String> {
    let path = plist_path();
    let dom = format!("gui/{}", uid());
    if on {
        let exe = std::env::current_exe().map_err(|e| format!("取程序路径失败：{e}"))?;
        let exe = exe.to_string_lossy().to_string();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建 LaunchAgents 失败：{e}"))?;
        }
        // 先卸载旧的（若已加载），忽略失败
        let _ = Command::new("launchctl")
            .args(["bootout", &dom, &path.to_string_lossy()])
            .output();
        std::fs::write(&path, plist_xml(&exe)).map_err(|e| format!("写登录项失败：{e}"))?;
        let out = Command::new("launchctl")
            .args(["bootstrap", &dom, &path.to_string_lossy()])
            .output()
            .map_err(|e| format!("执行 launchctl 失败：{e}"))?;
        if !out.status.success() {
            let _ = std::fs::remove_file(&path);
            return Err(format!(
                "launchctl bootstrap 失败：{}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        crate::log::info("launch", &format!("登录自启已开启：{exe}"));
        Ok(())
    } else {
        let _ = Command::new("launchctl")
            .args(["bootout", &dom, &path.to_string_lossy()])
            .output();
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("删除登录项失败：{e}")),
        }
        crate::log::info("launch", "登录自启已关闭");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_contains_exe_and_label() {
        let x = plist_xml("/Applications/RecentFolderDock.app/Contents/MacOS/recentfolderdock");
        assert!(x.contains(LABEL));
        assert!(x.contains("RunAtLoad"));
        assert!(x.contains("Contents/MacOS/recentfolderdock"));
        assert!(!x.contains("KeepAlive"));
    }
}
