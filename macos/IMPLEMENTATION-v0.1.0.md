# 最近文件夹快跳 · 实现契约 v0.1.0（macOS）

> 日期：2027-01-01 ｜ 状态：已实现并打包（贴窗/识别/双击唤醒真机验收通过；一键跳转待最终授权后复验）
> 定位：**给 AI / 维护者的可执行契约**（结构化、约束前置、参数化）。设计推演见 `WHITEPAPER-macOS-v1.0.md`；本文与白皮书冲突处以本文为准。
> 路径：`/Users/xtap/Documents/AI/recent-folder-dock` ｜ 二进制：`recentfolderdock`（lib `rfd`）｜ 版本：0.1.0

---

## 0. 产品口径（硬约束，不可回退）

| # | 约束 |
|---|---|
| C0 | **核心场景 = 在「上传 / 添加本地文件 / 打开文件 / 选择文件夹」窗口里一键跳到目标文件夹**。浮窗贴着该窗口、不遮挡内容；点列表**绝不调用 `open_in_finder`**（「开 Finder 我自己会开」） |
| C1 | 顶段是**整台电脑的全局时间线**（Finder / 文件对话框 / 各 App 浏览过的文件夹都算），**不是某个 App 自己的历史** |
| C2 | `--app` 只作上下文透传，**不参与任何算分**；`app_history` 仅出现在末段，绝不抢顶段 |
| C3 | 全局列表全局唯一：同一路径最多出现一次；末段跳过前两段已出现的路径 |
| C4 | 默认 **15 条**（8–15 可配）；顶段最多 6 条、末段最多 2 条 |
| C5 | 速度目标：CLI 全流程（含启动、读系统源、查真实时间戳）**≤ 100ms**（本机实测 ~90ms） |
| C6 | 视觉：浅/深色成对配色，行底隔行深浅（zebra），长路径中间省略保两头；胶囊不刺眼、不死黑 |
| C7 | AI 可调用全部功能：CLI `--json` 统一信封 + `--jump` / `--demo` + MCP stdio `--mcp` |

---

## 1. 数据源与真实时间戳

| 源 | 读取方式 | 权重 | 时间 |
|---|---|---|---|
| `Own`（`state.json` `own_mru`） | 本工具跳转记录 | 12 | **真实时间戳**（跳转时刻） |
| `PanelRecent` | `CFPreferencesCopyAppValue("NSOSPRecentPlaces", "com.apple.appkit.xpc.openAndSavePanelService")` + `NSURL` bookmark 解码 | 10 | MRU 数组顺序（下标映射） |
| `FinderRecent` | `com.apple.finder` / `FXRecentFolders` | 9 | 同上 |
| `FinderGoTo` | `com.apple.finder` / `GoToFieldHistory` | 7 | 同上 |
| `FinderDest` | `com.apple.finder` / `RecentMoveAndCopyDestinations` | 5 | 同上 |

- **零 TCC / 零触盘铁律（2027-01-01 真机踩坑后定案）**：系统 MRU 本身按「新→旧」有序，时间线用下标映射（`now - (idx+1)*7200`）即可；本工具 `own_mru` 保留真实时间戳。
- 曾尝试用 Spotlight `kMDItemLastUsedDate`（`MDItemCreate`）取全局真实时间，但 ad-hoc 签名 App 对「文稿/下载」下的路径调用会触发 macOS TCC「想访问下载/文稿文件夹」弹窗，且**可能阻塞调用线程**，导致双击 .app 后首启浮窗被挡（已实测复现）。按 ROI「不死磕单一技术点」原则彻底移除该调用；`draw::icon_for` 也改为系统通用 `folder` 符号，不再 `NSWorkspace.iconForFile`，`collect` 不再 `std::fs::metadata`。
- 未挂载卷的 bookmark 解码失败即跳过（`offline` 计数），**绝不尝试挂载**。
- 路径归一：`/tmp`、`/var` 与 `/private/...` 合并；去重键归一化，展示保留原文。
- 不做：SFL `RecentDocuments`（只收文件不收文件夹）、recentsd 私有库、Finder 前台窗口（待授权后可选补「打开中」标记）。

---

## 2. 排序（`src/rank.rs`，纯 Rust 可单测）

```text
item_score(weight, ts, count_7d, now) = weight + 10*exp(-age_h/72) + 2*ln(1+count_7d)
frequent_score(...)                   = 0.6*weight + 0.4*recency + 4*ln(1+count_7d)
```

| 段 | 标签 | 选取规则 | 槽位（max_items=15 / 8） |
|---|---|---|---|
| 1 `Timeline` | 最近打开 | 排除置顶后按真实 `ts` 倒序 | 6 / 5 |
| 2 `Frequent` | 常用 | 置顶按 `order` 最前（`score=∞`），其余按 `frequent_score` | 填满剩余（预留末段名额） |
| 3 `PerApp` | 各软件上次 | `state.own_mru` 最新 + `state.app_history[*].last_ts` 按时间倒序，跳过已用 key | 2 / 1 |

- 拼装顺序：先定稿 `freq_kept` 并写入 `used` → 再选 `PerApp` → 末段名额不足则由 `frequent_out` 剩余项补满 → `truncate(max_items)`。
- 已锁回归测试：`per_app_never_duplicates_frequent`、`app_history_goes_to_tail_never_top`、`app_history_does_not_change_top_ranking`。
- 同分：「ts 新者先 → path 字典序」，稳定可复现。

---

## 3. UI 契约（pt，主线程自绘 `src/mac/{ui,panel,draw,app}.rs`）

| 常量 | 值 |
|---|---|
| `PANEL_RADIUS` / 面板宽 | 10 / 340（可配 300–420） |
| `HEADER_H` / `SEC_H` / `ROW_H` | 28 / 18 / 38 |
| `MAX_VISIBLE_ROWS` / `TOAST_H` / `BANNER_H` | 8 / 26 / 26 |
| `CAPSULE_W` × `CAPSULE_H` | **88 × 24** |
| 状态机 | `Hidden → List → Capsule → Hidden`；4s 无操作收胶囊，30s 隐藏（`capsule_hide_after_ms=0` 永不）；对话框消失宽限 1500ms |
| 折叠触控 | 胶囊悬停变亮（`capsule_hover`）+ 小手光标；点击展开 List |

### 成对配色（`palette(dark)`，`src/mac/draw.rs`）

| token | Light | Dark |
|---|---|---|
| `tint` | `srgb(.975,.982,.990,.34)` | `srgb(.070,.085,.110,.28)` |
| `zebra`（隔行） | `srgb(.14,.19,.26,.05)` | `srgb(1,1,1,.045)` |
| `hover` | `srgb(.12,.17,.24,.09)` | `srgb(1,1,1,.10)` |
| `selected` | `accent .18` | `accent .26` |
| `name` / `sub` | `NSColor.labelColor` / `srgb(.20,.25,.32,.64)` | `NSColor.labelColor` / `srgb(.91,.93,.96,.70)` |
| `capsule_bg` | `srgb(.165,.220,.295,.95)` | `srgb(.215,.275,.355,.95)` |
| `capsule_hover` | `srgb(.215,.280,.365,.97)` | `srgb(.270,.340,.430,.97)` |
| `capsule_fg` | `srgb(.975,.980,.988,1)` | `srgb(.955,.965,.980,1)` |
| `capsule_stroke` | white `.14` | white `.16` |

- `theme`: `dark` / `light` / `auto`（其他值按系统 `effectiveAppearance` 判）；切换时 `panel::set_appearance(dark)` + `ui.dark = dark` 双写。
- 长路径：`text::ellipsize_middle` 注入 `NSAttributedString` 真测宽，头 35% + `…` + 尾 65% 且尾段对齐 `/` 分隔符，保住最后一级目录名。

---

## 4. 对话框检测、贴窗与跳转（核心链路）

### 4.1 三层识别（`src/mac/dialog.rs`，零屏幕录制权限）

| 层 | 判据 | 覆盖 |
|---|---|---|
| 1 | 最前 layer-0 窗口 owner 含 `openAndSavePanelService` | 标准系统 NSOpenPanel / NSSavePanel |
| 2 | 标题命中「打开/选取/选择/上传/添加文件/存储/保存/Open/Choose/Select/Save/Upload」白名单 | 标题可见时（如 CLI 探针） |
| 3 | **前台 App 的模态子窗口**：`pid == effective_frontmost_pid()`、面积 ≤ 同进程最大窗口 65%、w≥320 h≥200、未命中非文件标题黑名单 | Electron（WorkBuddy）等宿主自拥有的「打开」窗口；**未授权屏幕录制时 `kCGWindowName` 为空也能识别** |

- 关键坑（已实测）：浮窗弹出后 `NSWorkspace.frontmostApplication()` 会变成自己，故 `probe_dialog()` 与 `ax::jump()` 一律改用 `effective_frontmost_pid()`（从 `CGWindowList` 窗口栈反推，排除自身 pid）。
- 心跳 Hidden 500ms / 可见 200ms；`List / Capsule / Hidden` 任一状态检测到文件窗口即贴过去（不再要求 `Hidden`）。首启心跳打一条 `info` 诊断窗口栈。
- 主屏尺寸用 `CGDisplayBounds(CGMainDisplayID())`，不依赖 `NSScreen`（AppKit 事件循环运行后行为不一致）。

### 4.2 贴窗不遮挡（`panel::place_near` + `ui::max_rows`）

- 四个方向择优：**右 → 左 → 下 → 上**，只选能完整放下的一侧；四侧都放不下才选重叠最少的一侧并夹进可见区。
- `anchored_rows()` 按文件窗口四周可用高度动态压缩可见行数（3–8 行），实测 WorkBuddy 895×448「打开」窗口下压到 ~234–310px 贴在其外侧，不遮挡文件列表与按钮。
- 4s 无操作收 **88×24 扁胶囊**贴窗口左下角，触碰展开；`on_click_row` 点击瞬间再探测一次对话框。

### 4.3 跳转与权限最小集

- 跳转（worker 线程）：`⇧⌘G` → 轮询 `AXTextField/AXComboBox`（祖先含 `GoToWindow` 且含 `open-panel`/`save-panel`/`AXOpenPanel`/`AXSavePanel`）→ `AXValue` → `AXSelectedText` 插入 → CGEvent Unicode 打字 → Return → 100ms×12 轮询失焦（第 5 次补按 Return）；未失焦记 `ok_slow`。AX 常量统一走字符串查表 `axs("AX…")`。
- **权限清单（对外分享友好）**：
  - ✅ 不申请「访问文稿 / 下载 / 桌面」文件权限（零 `MDItemCreate` / `iconForFile` / `std::fs::metadata` 触盘）
  - ✅ 不申请网络、通知、自动化 AppleEvents；不读文件内容、不上传任何数据
  - ⚠️ **唯一可选权限 = 控制其他 App（AX + CGEvent）**：macOS 上跨 App 向文件选择窗口输入路径只有这一条系统 API，没有更窄的权限。仅用于发送 `⇧⌘G` 与路径文本。
  - **macOS 27.3 按目标应用授权适配（实测）**：27.3 把旧「辅助功能」拆成「系统与 App 保护覆盖」（普通 App，深链接 `?Privacy_Accessibility`）与「无障碍」（辅助技术，深链接 `?Privacy_AccessibilityApps`），且授权可限定具体目标 App。代码侧用 `dlsym` 运行时取 `kAXTrustedCheckOptionTargetBundleIdentifier` / `kAXTrustedCheckTargetAllApplications`（`"*"`），按目标 bundle id 判定 `AXIsProcessTrustedWithOptions`，不缓存；部分授权（非整机）时系统级 `CGEventPost` 被静默丢弃，改用 `CGEventPostToPid(host_pid)` 定向投递；`kAXTrustedCheckOptionPrompt=true` 在 27.3 不再弹窗，改为直接打开「系统与 App 保护覆盖」。旧系统常量不存在时回退 `AXIsProcessTrusted()` + `CGEventPost`。
  - **免授权降级模式（默认）**：检测到上传窗口 → 贴窗 → 点列表复制路径 + 自动收起浮窗 + toast「已复制路径 · 在上传窗口按 ⇧⌘G ⌘V 回车」。分享给别人时不开权限也能用；用户自愿在面板红条点开系统设置授权目标 App 后可一键跳转。
- 单击一律「跳转/复制路径」，**绝不 `open_in_finder`**；⌥+点击 = 置顶/取消置顶；键盘导航仅在浮窗启用（Anchored 不拦截键盘）。
- 双击 `.app` 时若已有实例：新进程写 `wake` 标记，运行实例 0.1s 内亮出浮窗 + toast，不再静默退出。

---

## 5. AI 集成契约

### 5.1 CLI（统一信封 `--json`）

```text
{"ok": true,  "data": {...}, "error": null}
{"ok": false, "data": null,  "error": {"code": "...", "message": "..."}}
```

| 命令 | 说明 |
|---|---|
| `--list [--json] [--app <id>]` | 分组候选（`--app` 仅透传） |
| `--demo [--json] [--app <id>]` | 面板渲染模型：sections / panel 几何 / counts / sources |
| `--jump <path> [--app <id>] [--json]` | 对当前系统文件对话框跳转；失败退出 1 + `error.code` |
| `--set k=v` / `--pin` / `--unpin` / `--ban` / `--unban` / `--reset-state --yes` | 配置与状态写盘 |
| `--check [--json]` / `--stats [--json]` / `--probe <ax\|win\|dialog\|all>` | 自检 / 统计 / 真机探针 |
| `--mcp` | MCP stdio（JSON-RPC 2.0 行分隔） |
| `--help` / `--version` | 用法 / 版本 |

### 5.2 MCP 工具（11 个，`src/mcp.rs`）

`list_recent_folders` · `get_status` · `get_stats` · `jump_to_folder` · `set_config` · `pin_folder` · `unpin_folder` · `ban_folder` · `unban_folder` · `reset_state` · `render_panel_demo`

### 5.3 演示/测试环境变量（仅开发期）

| 变量 | 作用 |
|---|---|
| `RFD_DATA_DIR=<dir>` | 隔离 config/state/logs |
| `RFD_DEMO_SHOW=1` | ≈0.3s 后自动呼出浮窗 |
| `RFD_DEMO_QUIT_MS=<ms>` | 到时自动 `terminate` |
| `RFD_LOG=debug` | DEBUG 日志（含 5 tick 一次的 trace） |

### 5.4 配置默认值（`config.json`）

```json
{"version":1,"enabled":true,"auto_popup":true,"auto_popup_apps_off":[],
 "launch_at_login":false,"hotkey":"ctrl+alt+f","max_items":15,
 "collapse_after_ms":4000,"capsule_hide_after_ms":30000,"panel_width":340,
 "theme":"auto","confirm_clipboard_fallback":true,"pinned":[],"banned":[]}
```

---

## 6. 实际依赖与打包（与白皮书差异）

- **实际依赖**：`objc2 0.6.5` / `objc2-foundation 0.3.2` / `objc2-app-kit 0.3.2` / `objc2-quartz-core 0.3.2(CALayer)` / `objc2-core-foundation 0.3.2` / `objc2-core-graphics 0.3.2` / `global-hotkey 0.11` / `serde` / `serde_json` / `fs2` / `libc`。
- **已弃用**（白皮书里写过但未采用）：`tray-icon`、`objc2-application-services`、`objc2-service-management`、`plist`、`lexopt`。状态栏直接 `NSStatusItem` + SF Symbol `folder.fill`（`isTemplate=true`，实心更易辨认；`LSUIElement=true` 故不占 Dock 图标）；登录自启走 LaunchAgent `com.startap.recentfolderdock`；参数手写解析。
- **release profile**：`opt-level="z"`, `lto=true`, `codegen-units=1`, `panic="abort"`, `strip="symbols"`。
- **打包**：`bash scripts/build_mac.sh` → `dist/最近文件夹快跳/RecentFolderDock.app`（2.6MB，`codesign --force --deep --sign -` + `--verify --deep --strict`）+ `dist/最近文件夹快跳-v0.1.0-macOS.zip`（2.2MB，带 `首次打开必看.txt`）。

---

## 7. 验收状态

| 项 | 结果 |
|---|---|
| `cargo fmt` / `clippy --all-targets -- -D warnings` | 通过，零警告 |
| `cargo test` | 53 passed |
| `cargo build` + `--demo --json` | 通过，~90ms/次 |
| GUI 浅色 / 深色 / 胶囊截图 | 已目视核对（zebra、对比度、中省略、胶囊配色） |
| **双击 `.app` 端到端** | 已实测：0.1s 内自动弹浮窗 + toast 提示菜单栏入口，零文件访问 TCC 弹窗，顶部菜单栏实心文件夹图标可见；重复双击唤醒已有实例 |
| **WorkBuddy 上传窗口贴窗端到端** | 已真机实测：`+ → 添加文件 → 本地文件` 弹出 895×448「打开」窗口 → 首次心跳识别 `WorkBuddy/` → 面板贴其外侧不遮挡 → 4s 收胶囊；CLI `--probe dialog` 同步命中 |
| **小尺寸图标** | 16/32/64px 换简版蓝紫文件夹（去放射渐变与小时钟），解决 Finder 列表缩略图「花色麻点」；大尺寸保留原图标 |
| `.app` + zip 打包与签名 | 通过（`codesign --verify --deep --strict`） |
| **P0 待星大真机** | 在「系统与 App 保护覆盖」给「最近文件夹快跳」授权目标 App（或整机）后，实测点列表一键跳转（⇧⌘G 注入路径）、`⌃⌥F` / 状态栏图标真实按键；确认是否补「Finder 已打开窗口」标「打开中」 |

## 8. 风险与限制

1. 系统 Finder / 面板 MRU 无精确时间戳，时间线按各源「新→旧」数组顺序合并；仅本工具自身跳转有真实秒级时间。
2. 「最近打开且尚未关闭」目前仅实时识别系统文件对话框；Finder 已打开窗口需授权后读 AX，未接入。
3. ad-hoc 签名 → 重新构建后系统 TCC 需重新授权（27.3：系统设置 → 隐私与安全性 → 系统与 App 保护覆盖，选目标 App 或整机）；首次被 Gatekeeper 拦时按 zip 内《首次打开必看.txt》右键打开。
4. `mcp::set_config launch_at_login` 写 LaunchAgent 系统路径，须在 `.app` 稳定位置下使用。
5. 历史调试版本曾触发 macOS TCC「访问下载/文稿」弹窗；若屏幕上残留该旧弹窗，点「不允许」关闭即可，当前版本不再请求该权限。
