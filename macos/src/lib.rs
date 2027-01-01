//! RecentFolderDock (最近文件夹快跳) — macOS 端核心库。
//!
//! 纯逻辑模块（config/state/text/rank/sources/log）与 macOS 平台层（mac/）分离，
//! 纯逻辑部分不依赖 AppKit，可在任意线程运行且可单元测试。

pub mod cli;
pub mod config;
pub mod log;
pub mod mcp;
pub mod rank;
pub mod single_instance;
pub mod sources;
pub mod state;
pub mod text;

#[cfg(target_os = "macos")]
pub mod mac;

/// 是否已获整机控制权限（macOS 27.3：系统与 App 保护覆盖，非 macOS 恒为 false）。
pub fn mac_ax_trusted() -> bool {
    #[cfg(target_os = "macos")]
    {
        mac::ax::is_process_trusted()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}
