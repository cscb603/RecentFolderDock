# 最近文件夹快跳（RecentFolderDock）· macOS 端实现设计白皮书 v1.0

> 日期：2027-01-01 ｜ 状态：**设计稿（留档）**；**实现口径以 `IMPLEMENTATION-v0.1.0.md` 为准**（依赖、排序三段分组、配色、AI 接口均已按实现更新，本文 §0/§3/§7/§8/§9 部分内容已被取代）
> 原状态：设计定稿，待评审 → 进 P0 真机探针
> 上游依据：`~/Downloads/ARLink/跨平台设计要求与白皮书.md`（v3.0，下称「总白皮书」）
> 本文只解决一件事：**把总白皮书 macOS 那一端，落成一份按 AI 可执行契约写的实现稿**——选什么轮子、走什么链路、参数是多少、哪里没验证、怎么验收。
> 关键词：只读系统 MRU、AX 事件驱动、`openAndSavePanelService`、Go to Folder 直填、不抢焦点 NSPanel、唯一权限 = 辅助功能。

---

## 0. 结论速览（TL;DR）

| 决策点 | 定论 | 依据 |
|---|---|---|
| 语言/UI | **Rust + objc2（AppKit 原生绘制）**，不上 Tauri / egui / winit | 单文件 ≤1.5MB、不抢焦点面板与 AX/CG 全原生、NFR 体积/内存；参考实现 Hopsheet/right-folder 均为原生窗口 |
| 状态栏 | crate `tray-icon 0.29`：`with_menu_on_left_click(false)` + `with_menu_on_right_click(true)` | 左键出浮窗、右键出标准菜单（FR4），API 已核对 |
| 全局热键 | crate `global-hotkey 0.11`（Carbon，无需辅助功能权限） | 默认 `⌃⌥F`，可配 |
| 对话框发现 | **CGWindowList 取最前 layer-0 窗口** → owner 是系统进程 `openAndSavePanelService` 即「系统文件对话框」；触发靠 **AXObserver 通知（80ms 合并）+ 500ms 轻量心跳** | Hopsheet `DialogFinder/Watcher.swift` 生产验证；本机实测 CGWindowList 可读 owner/bounds（无需录屏权限） |
| 对话框跳转 | 只走 **⇧⌘G「前往文件夹」字段**：AX 直查聚焦字段 → 设 `AXValue`（回读校验）→ 必要时 `AXSelectedText` 插入 / Unicode 分块打字 → Return → 轮询字段失焦确认收起；失败才剪贴板兜底 | Hopsheet `Jumper.swift` / Peekaboo `FileDialogNavigation.swift` 双实证；**不依赖** `PathTextField`（展开态才有的那个） |
| 最近文件夹来源 | ① `NSOSPRecentPlaces`（打开/保存面板的最近位置）② Finder `FXRecentFolders` ③ Finder `GoToFieldHistory` ④ Finder `RecentMoveAndCopyDestinations` ⑤ 自身跳转历史 + 按 App 历史 | **本机全部实测可解析**（第 1 节），是目前同类开源（Hopsheet/right-folder）都没做的差异点 |
| 权限 | **只要「辅助功能」一项**。不要「自动化(Finder)」、不要录屏、不要管理员、不联网、不用沙盒 | Hopsheet 要 Automation；我们读偏好域 + AXDocument 可绕开 AppleScript |
| 内存目标修正 | 总白皮书 ≤8MB 是 Windows 实测目标；macOS 上 AppKit 进程常驻 `phys_footprint` 现实值 **20–35MB**（共享框架页为主），本机目标按 **≤35MB footprint / 空闲 CPU ≈0%** 验收 | 这是 macOS 平台基线，不虚报；将在 P1 实测写回 |
| 体力活来源 | 直接借鉴 **Hopsheet（MIT）**、**right-folder（MIT）**、**Peekaboo（Apache/MIT，见仓库）** 的成熟链路与踩坑注释；Windows 端仍按总白皮书（QuickPane 思路 + §2 铁律） | 「先查后试」，不重复造轮子 |
| 本轮不做 | Finder 前台窗口（新版 Finder 常无 `AXDocument`）、SFL 最近文档反推父目录、应用内自绘对话框（Firefox 等 Gecko 除外，见 §5.2 降级） | ROI 取舍 |

---

## 1. 前置调研结果（全部有出处/有实测）

### 1.1 本机实测：数据源真实存在且可解析（macOS 27.3.1，2027-01-01）

探针脚本已存 `probes/`（`probe.swift` `ud.swift` `sfl.swift` `win.swift` `sym.swift` `ax1.swift`），可直接复跑。

| 数据源 | 位置/域 | 实测结果 | 结论 |
|---|---|---|---|
| 打开/保存面板最近位置 | `com.apple.appkit.xpc.openAndSavePanelService` 域键 `NSOSPRecentPlaces` | **10 条**：`NSData` 数组，魔数 `book`（CFURL bookmark）。`NSURL(resolvingBookmarkData:)` 解码：2 条本地（`~/Downloads/ARLink`[stale]、`~/Documents/AI`）+ 8 条落在**未挂载**外置卷 `XTAP1T`/`Ventoy`（解析立即报 `Code=4 file doesn't exist`，不卡） | ① 首选源；② **必须处理「卷不在」**：标灰/跳过，不阻塞 UI |
| Finder 最近文件夹（前往→最近使用） | `com.apple.finder` 域 `FXRecentFolders` | **9 条** `{name, file-bookmark}`，全部成功解码，含深层路径（`…/share_page/朋友圈发布包`） | 主力源 |
| Finder 前往文件夹历史 | `com.apple.finder` 域 `GoToFieldHistory` | **5 条**纯字符串路径，含深层工作目录 | 主力源（用户主动敲过的深路径） |
| Finder 移动/拷贝目的大全 | `com.apple.finder` 域 `RecentMoveAndCopyDestinations` | **9 条** `file://` 百分号编码 URL | 辅助源（权重低） |
| 最近文档 SFL | `~/Library/Application Support/com.apple.sharedfilelist/com.apple.LSSharedFileList.RecentDocuments.sfl4` | NSKeyedArchiver 归档，10 条全是**文件**不是文件夹 | **不做**（文件反推父目录噪声大） |
| 跨域读取方式 | `UserDefaults(suiteName:)` 实测读到 10/9/5 条 | 正式实现用 `CFPreferencesCopyAppValue(key, domain)`（经 cfprefsd 取最新值、零副作用；直接读 plist 文件可能滞后） | 定案 |
| 前台窗口几何 | `CGWindowListCopyWindowInfo([.optionOnScreenOnly])` | 无需录屏权限即拿到 owner/pid/bounds/layer | 对话框定位用 |
| 菜单栏符号 | `NSImage(systemSymbolName:)` 实测 `folder.clock` / `folder.badge.clock` **均不存在**；`clock.arrow.circlepath` 存在 | 总白皮书 §3.1 写的 `folder.clock` 是错的；**必须自制模板图标**（§9.4） |
| 辅助功能权限 | 本会话 shell `AXIsProcessTrusted() == false` | AX 链路本机无法当场跑通 → 列入 **P0 必验清单**（§13），但两条独立开源实现已生产验证同一链路 |

### 1.2 可直接借鉴的开源实现（都逐文件读过源码）

| 项目 | 许可/语言/热度 | 对我们的价值 | 借鉴点（不复制代码，学做法） |
|---|---|---|---|
| **jackie30O7/Hopsheet** | MIT · Swift · 2026-12 活跃 | **最接近的完整参照**：菜单栏 App + 侧栏贴 Open/Save 对话框 + 跳转 + 权限 + 单实例 | `Watcher.swift`（AXObserver 7 通知 + 80ms 合并 + 断权限重挂）、`DialogFinder.swift`（CGWindowList 判 `openAndSavePanelService` 最前窗 + Gecko 特判 + `canType` 安全判定）、`Jumper.swift`（⇧⌘G 字段定位/直填/回读/重按/防连点/剪贴板兜底）、`Sidebar.swift`（NSPanel 配置：`[.borderless, .nonactivatingPanel]`、`canBecomeKey=false`、`level=.floating`、`collectionBehavior=[.canJoinAllSpaces,.fullScreenAuxiliary,.ignoresCycle]`、`NSVisualEffectView(.popover,.behindWindow,.active)`、圆角 10）、`ScreenFit.swift`（超高滚屏） |
| **stanczykwyatt/right-folder** | MIT · Swift · 2026-11 | Hopsheet 的灵感来源；更小更干净 | 同上链路的最初版本；「面板旁挂 + 只用辅助功能」的权限模型 |
| **openclaw/Peekaboo** | 自动化工具（5.7k★） | 对话框驱动最细的工程实现 | `DialogElementClassification`：文件面板靠 `AXIdentifier ∈ {open-panel, save-panel}`（语言无关），标题词仅兜底；`DialogService+FileDialogNavigation`：AX 优先、键入兜底、**回读校验目录不对就回退 Go to Folder**；AX 调用统一 0.05–0.3s 超时 |
| **lso2/QuickPane** | GPL-3.0 · C#/Win | 仅作 Windows 端参照（总白皮书已列）；**不复制源码** | 最近文件夹靠自身采集 + 回读校验思想 |
| **Default Folder X** | 商业闭源 | 品类存在的证明（付费标杆） | 说明需求真实；我们做免费开源替代 |

### 1.3 已核实的 macOS 机制事实

1. **macOS 10.15+ 打开面板一律由独立进程绘制**（Apple 文档明示），进程可执行名含 `openAndSavePanelService`；它在 WindowServer 里是 layer-0 普通窗口，**位于最前时 `CGWindowList` 第一项就是它** → 检测「是否有对话框」和「对话框几何」都不用扫 AX 树（Hopsheet 生产验证）。
2. **但 AX 树挂在宿主 App 上**：对宿主 App 的 `kAXFocusedUIElementAttribute` 取到的聚焦元素，向上走 `kAXParentAttribute` 能走到 `AXIdentifier == "open-panel" | "save-panel"`（或 `kAXSubrole` = `AXOpenPanel`/`AXSavePanel`）的祖先 → 这就是跳转前「对话框是否真的在、焦点在哪」的判据（Hopsheet `GoToFolder.run` 第 367–368、482–490 行）。
3. **「前往文件夹」小窗**：`AXIdentifier == "GoToWindow"` 容器内的 `AXTextField`，`AXIdentifier == "PathTextField"`；打开方式 = 给宿主 App 发 `⇧⌘G`（CGEvent，需按当前键盘布局找键码）。
4. **直填路径必须带结尾 `/`**（`path + "/"`），否则对话框会「选中该文件夹」而不是「进入」；字段回读要容忍 `~` 展开与 standardizing 差异；写入优先 `AXValue`，不行退 `AXSelectedText` 插入，再不行 `AXSelectedTextRange` 全选 + **CGEvent Unicode 分块（≤16 UTF-16/块）打字**（与输入法/键盘布局无关）；含换行/控制字符的路径禁止打字（会被当 Enter）。
5. **Return 只可在焦点仍在该字段时按**（否则可能按到对话框的「存储」）；按完轮询「焦点是否离开字段」判断小窗收起，0.5s 未收则补按一次；整个跳转加 1s 忙锁 + 「最新一次生效」队列，防双击连发（第二次 Return 可能直接存盘）。
6. **安全性红线**：每一步按键前确认「目标 App 仍在前台 + 目标 App 自己的窗口在最上（无别的 App 浮窗盖住）」，否则绝不打字；路径不存在 → 只 beep 不动作；否则 `⌘A/⌘V/Return` 会落在文档窗口里毁内容（Hopsheet `canType`）。
7. **跳转期间小窗会短暂盖住对话框**：检测层必须把「对话框消失」宽限 **1.5s** 才判定关闭，否则面板会闪一下（`StartFolderTracker` / `isCoveringDialog`）。
8. **AX 超时与退避**：`AXUIElementSetMessagingTimeout(systemWide, 0.3)`；某 pid 一旦 `cannotComplete` 记录 1s 内不再问它，防卡死 App 拖住定时器。
9. **`tray-icon 0.29`**：提供 `with_menu_on_left_click(false)` / `with_menu_on_right_click(true)` / `with_icon_templated` / `with_autosave_name` / `with_guid`（Windows NIF_GUID）；点击事件 `TrayIconEvent::Click{ button, button_state, rect, .. }`，`rect` 可做无对话框时浮窗锚点。
10. **`objc2-application-services 0.3.2`** 含 `AXUIElement / AXObserver / AXValue / AXError / AXIsProcessTrustedWithOptions`（feature 拆分，实现时按 `AXUIElement` 等 feature 开）；`objc2-service-management 0.3.2` 含 `SMAppService`（macOS 13+ 登录自启）。
11. **`global-hotkey 0.11`** 事件循环须在主线程创建（与 `NSApplication::run` 同一 runloop 即可），事件经 `GlobalHotKeyEvent::receiver()` 或 `set_event_handler` 取。

---

## 2. 与总白皮书的对齐与差异（Mac 端）

| 总白皮书条目 | Mac 实现 | 说明 |
|---|---|---|
| FR1 对话框出现自动浮出 8～15 条 | ✅ 同 | 默认 8 条、上限 15 条；见 §5、§7 |
| FR2 单击跳转，失败有可见提示或剪贴板兜底 | ✅ 同 | 三级链 + 行内 toast（§5.4、§9.5） |
| FR3 全局快捷键 | ✅ 默认 `⌃⌥F` | 可配（§8） |
| FR4 菜单栏左键浮窗、右键 4 项菜单 | ✅ 同（`tray-icon`） | §10.1 |
| FR5 4 项固定菜单 + 退出彻底 | ✅ 同 | 勾选项用 `CheckMenuItem`，状态读 config |
| FR6 4 秒收胶囊、胶囊 30 秒隐藏（0=不隐） | ✅ 同 | 状态机 §9.2 |
| FR7 当前程序上次文件夹优先、置顶/屏蔽/频次 | ✅ 同 | 排序 §7（app_history 加权） |
| FR8 单实例 + CLI | ✅ 同（`flock` + `--check/--list/--stats/--set/--pin/--ban`，新增 `--unpin/--unban/--json`） | §8 |
| §3.2「SFL RecentDocuments 解析」 | ❌ 不做（实测全是文件）；改为 **NSOSPRecentPlaces + Finder 三键** 四个真·文件夹源 | 实测驱动，见 §1.1、§6 |
| §3.2「AX observe 检测 AXSheet 出现」 | 🔁 改为 **AXObserver 通知触发 + CGWindowList 判定**（`openAndSavePanelService` 最前窗），AX 仅用于跳转前确认 | 更稳、零误判、免扫树；见 §5.1–5.2 |
| §3.2「降级：NSWorkspace.open / 剪贴板」 | ✅ 保留：非标准对话框 / 无对话框（热键场景）时，**有对话框→剪贴板兜底；无对话框→问号不适用（热键场景仅展示列表，点击=Finder 打开该文件夹 or 复制？见 §5.4 决策）** | 定案：热键/菜单栏场景单击 = `NSWorkspace.open(folder)` 在 Finder 打开（符合 FR3「随时呼出」直觉），右键行/⌥点击 = 只复制路径 |
| §4.1 中间省略保住最后一级 | ✅ 同算法（实测像素宽 + 头 35% / 尾 65% + 尾段对齐到分隔符） | §9.3 |
| §4.2 圆角 8px | 🔁 macOS 用 **10px**（`NSVisualEffectView(.popover)` 原生圆角） | 平台原生观感优先，差异 2px 不跨端强求 |
| NFR2 内存 ≤8MB | 🔁 macOS 按 **footprint ≤35MB** 验收 | 平台基线差异，见 §0 |
| NFR3 体积 ≤1MB | 🎯 目标 ≤1.5MB（LTO + strip + `opt-level="z"` 仍超则放宽到 2MB 并记录） | objc2 栈实际体积以 P1 实测为准 |
| NFR4–NFR8 | ✅ 同；另加「仅辅助功能一项权限」 | §11 |

---

## 3. 技术选型

### 3.1 依赖清单（版本均为 2027-01-01 crates.io 最新稳定）

| crate | 版本 | 用途 | 备注 |
|---|---|---|---|
| `objc2` | 0.6.5 | Objective-C 运行时、`define_class!`、`MainThreadMarker` | 全生态统一 0.6 |
| `objc2-foundation` | 0.3.2 | NSString/NSArray/NSDictionary/NSURL/NSData/NSDate/NSKeyedUnarchiver/NSNotificationCenter/NSRunLoop | features 按需 |
| `objc2-app-kit` | 0.3.2 | NSPanel/NSView/NSApplication/NSVisualEffectView/NSAttributedString 绘制/NSFont/NSColor/NSImage/NSWorkspace/NSScreen/NSEvent/NSPasteboard/NSTrackingArea/NSMenu | 核心大头 |
| `objc2-application-services` | 0.3.2 | AXUIElement/AXObserver/AXValue/AXIsProcessTrustedWithOptions | 需 feature `AXUIElement` 等 |
| `objc2-core-foundation` | 0.3.2 | CFString/CFArray/CFURL/CFPreferences/CFRunLoop | |
| `objc2-core-graphics` | 0.3.2 | CGEvent/CGEventSource/CGWindowListCopyWindowInfo/CGDisplayBounds | |
| `objc2-service-management` | 0.3.2 | `SMAppService.mainApp` 登录自启（macOS 13+） | 12 走 LaunchAgent 回退 |
| `tray-icon` | 0.29.0 | 菜单栏图标 + 右键菜单（内含 `muda 0.22`） | `with_menu_on_left_click(false)` |
| `global-hotkey` | 0.11.0 | 全局热键 | Carbon `RegisterEventHotKey` |
| `plist` | 1.11.1 | 读取偏好 plist 文件（CFPreferences 失败时兜底） | |
| `serde` + `serde_json` | 1.x（`serde_json 1.0.158`） | config/state/--json | derive |
| `lexopt` | 0.3.2 | 极简参数解析（比 clap 省 ~300KB） | |
| `fs2` | 0.4.3 | `flock` 单实例锁 | 或 `libc` 直调 |
| `libc` | 0.2 | `getfsstat`/`stat`/`kill` 等少量 syscall | |

明确**不用**：Tauri / egui / winit / tokio / 任何 HTTP 客户端 / 任何数据库 / `accessibility` 第三方高层包装（AX 直接用 objc2 薄封装，避免再引一层不受控依赖）。`core_lib` 也不引（它是 egui 向的，本项目无窗口 chrome 需求，仅参考其路径规范）。

### 3.2 图标资产

- 应用图标：交接包 `recent-folder-dock-icon.icns`（1.9MB，`icp4` 起头，含多尺寸）→ 直接进 `Contents/Resources/AppIcon.icns`；`CFBundleIconFile=AppIcon`（**不带 `.icns` 后缀**，铁律）。源码侧保留 `assets/icon.png`（1024×1024）供 `png2icns` 重生成。
- 菜单栏模板图标：系统**没有** `folder.clock` 符号（已实测）。自制 `assets/menubar/icon_{suffix}.png`（18pt：`@1x 18×18`、`@2x 36×36`、`@3x 54×54`，**纯黑 + alpha**，`isTemplate=true` 自动适配深浅色与选中态）：SF Symbol `folder` 轮廓（或等线宽矢量自绘）+ 右下角叠 `clock` 小徽章；由 `scripts/gen_menubar_icon.swift` 用 `NSImage(systemSymbolName:"folder") + "clock"` 合成导出，一次生成入库。

---

## 4. 架构与线程模型

```
┌───────────────────────────── 主线程（NSApplication runloop） ─────────────────────────────┐
│  NSApplication(accessory, LSUIElement)  ── 50ms 泵定时器 ──► 消费 Event 通道                 │
│   ├─ RFPanel（NSPanel 子类，三态：Hidden / List / Capsule）                                   │
│   │    └─ RFView（自绘行/头/胶囊/toast；NSTrackingArea 悬停；滚轮；键盘）                      │
│   ├─ StatusItem（tray-icon：左键→List(floating) 右键→4 项菜单）                               │
│   ├─ HotKey（global-hotkey → Event::Hotkey）                                                  │
│   ├─ 配置/状态写盘（config.rs 原子写；state.rs 仅跳转后写）                                     │
│   └─ 定时器：StateMachine（4s/30s）、可见时 200ms 跟随、空闲 500ms 心跳（只查 CGWindowList）     │
└───────────────────────────────────────────────────────────────────────────────────────────┘
        ▲ Event 通道（std::sync::mpsc / crossbeam 可选，标准库够）        │
        │                                                               ▼
┌───────┴─────────────────────── 后台线程：AX Worker（独立 CFRunLoop） ───────────────────────┐
│  FrontAppWatcher：AXObserver（7 通知，80ms 合并） + NSWorkspace.didActivateApplication 通知  │
│  DialogProbe：CGWindowList 最前窗 → openAndSavePanelService? → AX 确认宿主/FocusedUIElement  │
│  JumpExecutor：GoToFolder 状态机（AX 直填→回读→Return→失焦确认），所有 CGEvent/AX 调用在此    │
│  SourcesLoader：偏好域读取 + bookmark 解码（带 500ms 预算，结果缓存 2s）                     │
└───────────────────────────────────────────────────────────────────────────────────────────┘
```

**线程铁律**（AI 实现时当约束）：

| # | 规则 |
|---|---|
| T1 | AppKit（窗口/视图/Pasteboard 写/NSWorkspace.open）**只在主线程**；AX/CGEvent/偏好解析**只在 AX Worker**（AXObserver 回调也一样，回调只 `tx.send`，不做任何 AX 调用） |
| T2 | 所有跨线程 AX 引用用 `AXUIElement`（CF 类型，Send 需 `Retained` 包装并保证只在 Worker 用），不往主线程传 AX 对象 |
| T3 | 每个 AX 调用前 `AXUIElementSetMessagingTimeout(0.3)`；`cannotComplete` 的 pid 进入 1s 退避表（≤100 项） |
| T4 | 主线程任何路径不得同步等 Worker（不 `join`/不 `recv` 阻塞）；Worker→主线程只发事件 |
| T5 | 配置**每次入口现读磁盘**（`config.rs::load()` 每次从文件读，不缓存；CLI 改了立即生效）；只有 `state.json` 与 UI 内存在主线程读写 |
| T6 | 所有异常路径必须回到 `Hidden` 并清理定时器/监听（`defer` 式：状态迁移一个函数管） |

---

## 5. 关键流程

### 5.1 检测触发（何时去问「现在有对话框吗」）

1. **AXObserver**：对当前**前台 App**（`NSWorkspace.shared.frontmostApplication`）挂 7 个通知：
   `AXFocusedWindowChanged` `AXWindowCreated` `AXSheetCreated` `AXMainWindowChanged` `AXFocusedUIElementChanged` `AXWindowMoved` `AXWindowResized`。
   回调 → 置脏 + 80ms 合并去抖 → 发 `Event::DialogsMaybeChanged`。
   前台 App 切换（`NSWorkspace.didActivateApplicationNotification`）→ 拆旧 observer、挂新 observer、去抖 → 同上。
   `AXSheetCreated` 对独立弹窗（非 sheet）不触发也没关系：`FocusedWindowChanged/WindowCreated` 会来；且还有心跳。
2. **心跳**：`Hidden` 时 500ms 一次，`Visible` 时 200ms 一次。**只做** `CGWindowListCopyWindowInfo(.optionOnScreenOnly)` 取前 3 个 layer-0 窗口看 owner，**不发 AX 调用**（过了权限丢失/通知漏发的兜底，实测开销 <0.1% CPU）。心跳同时负责：`ensureWatching()`（权限重新勾上后补挂 observer）、面板跟随对话框移动/resize（可见时 200ms）。
3. **权限门禁**：`AXIsProcessTrusted()` 为 false → 不发 `⇧⌘G`、不调 AX（跳转只走剪贴板提示路径）；检测退化为纯心跳 CGWindowList（仍能识别对话框并浮出面板，只是跳转降级为复制路径）。首次启动弹系统授权框（§11）。

### 5.2 判定「这是不是文件对话框、属于谁」（DialogProbe，Worker 内）

```text
输入：CGWindowList 最前若干 layer==0、非自身进程、alpha>0.01、w≥120、h≥80 的窗口
front = 第一项
if procPath(front.pid) 含 "openandsavepanel"（或 ownerName 含 "open and save panel"）:
      → 是系统文件对话框；owner_app = 当前 frontmostApplication（宿主 App）
      → frame = CGWindowBounds（WindowServer 坐标，左上原点）
else if 旧式/内嵌：宿主 App = front.pid；取 AXFocusedWindow：
      其自身或 AXSheet 子节点中 AXIdentifier ∈ {open-panel, save-panel} → 是；frame = AX position/size
      否则 → 不是（普通窗口）
else if front.pid 是 Gecko（bundle 内存在 Contents/MacOS/XUL）且 AX 窗口数 < WindowServer 同 pid 窗口数(≥300×150 且 ≥150 高):
      → 是 Gecko 自绘对话框（Hopsheet 做法，来自 yazi-pick）；frame = CG bounds；跳转只能走按键兜底
else → 无对话框
```

- **`canType` 安全判定**（只有为 true 才允许发任何按键）：目标 App 等于当前 frontmost；对话框存在；若对话框在系统进程里，则 WindowServer 列表里目标 App 最上层窗口 layer==0（没有别的 App 的置顶浮窗盖住它）。否则只做 UI 展示、跳转走剪贴板。
- **对话框消失判定**：连续看不到 ≥1500ms 才认为关闭（宽限 GoTo 小窗盖住 + 跳转中状态）；看到即清零（`StartFolderTracker` 思路）。
- 归类结果结构：`DialogTarget { app_pid, app_bundle_id, app_name, frame_top_left, cg_window_id, kind: SystemService|AppOwn|Gecko }`。
- **录制归因**（用于 §7 app 加权）：跳转成功 → 更新 `state.app_history[bundle_id]`。

### 5.3 几何与锚定（主线程，Cocoa 坐标）

- 坐标换算：`cocoa.y = primaryScreen.frame.height - wx.y - wx.height`（以主屏左上为原点的 WindowServer 坐标系 → Cocoa 左下原点）；`NSScreen.screens` 遍历找包含点的屏，翻转/夹取都在 Cocoa 坐标做。
- 面板尺寸：`W = 340`；`H = 6 + 28 + rows*38 + 6`（rows = min(列表条数, 8)）；内容超过 8 条 → 视口内滚轮滚动，最多 15 条。
- 锚定（Anchored）：`x = clamp(dialog.minX, vis.minX+8, vis.maxX-W-8)`；优先**对话框下方** `y = dialog.minY - 8 - H`；若 `y < vis.minY + 8` → 翻转上方 `y = dialog.maxY + 8`；仍越界 → 夹到屏幕内取空间大的一侧。
- 无锚点（Floating，热键/状态栏左键）：`rect`（tray-icon 事件带的图标矩形）→ 面板贴其下方右对齐；热键 → 鼠标所在屏顶部居中偏上（`NSEvent::mouseLocation`）。
- Capsule：`64×18`，贴在对话框左下角 `x = dialog.minX, y = dialog.minY - 8 - 18`（越界同规则翻转）；Floating 模式贴锚点同侧。
- 跟随：可见期间 200ms 心跳重取 frame；变化 → `setFrameOrigin`（仅位置/高度变化时重设，避免闪烁）。

### 5.4 跳转（JumpExecutor，Worker 内，串行状态机）

**前提**：`AXIsProcessTrusted() && canType && path 是目录且存在`（外置/网络卷慢路径用 `getfsstat(MNT_NOWAIT)` 判断，不碰盘；不存在 → `NSSound.beep()` 提示 + 行内灰字「文件夹不存在或卷未连接」）。

```
输入：path
幂等保护：is_jumping ? (若 path != current_path 记 next=path，结束后执行；同 path 双击忽略) : 开始
busy_until = now + 1.0s
focused = AX(app).focusedUIElement            // 必须存在，否则 → L4
dialog  = focused 的祖先链中 identifier∈{save-panel,open-panel} 或 subrole∈{AXOpenPanel,AXSavePanel}
if dialog 不存在 → L4（判为“对话框对 AX 不可见”）
if !isFront(app) → 失败

L0 已开着 GoTo 字段？ focused 是 AXTextField（非 search/secure）且 identifier=="PathTextField" 且祖先含 identifier=="GoToWindow" → 直接用；否则：
L1 发 ⇧⌘G（keycode 按当前键盘布局用 TIS/UCKeyTranslate 查 "g"（⌘ 态）；fallback ANSI kVK_ANSI_G=5）。flags=[cmd|shift]，带 unicode "g"
   轮询（50ms，≤2.0s）：focused 变成「新出现的 AXTextField|AXComboBox（非 search/secure）且仍是 dialog 的后代」→ 得 field
   若 0.8s 仍无变化 → 补按一次 ⇧⌘G（对话框忙时偶发丢键）
   仍无 → 失败（若超时：Esc 关闭残留 GoTo，return）
L1 填值：text = path == "/" ? "/" : path + "/"
   AXSetValue(field, AXValue=text) 成功 && 回读 holds(value, path) → ok
   否则：AXSetValue(field, "") → AXSetValue(field, AXSelectedText=text)（不经过键盘，输入法免疫）→ 回读
   再否则：若 path 含控制字符/换行 → 放弃(关闭 GoTo, Esc)
           AXSetValue("") + 设 AXSelectedTextRange 全选 + CGEvent Unicode 分块打字（每块 ≤16 UTF-16，keyCode=0，flags=[]，post .cghidEventTap）
   每步前确认 field 仍是 focused（stillThere）
   等 100ms 回读 AXValue，不 holds(path) → Esc + 失败
L2 Return：stillThere && isFront → CGEvent Return(keyCode 36, "\r")
   轮询 100ms×12：focused != field 或 !isFront → 成功
   第 5 次仍 focused==field → 补按一次 Return；12 次后仍同 → 视为成功返回（慢磁盘交给系统）
L3 成功：记 jump 日志（method=ax_value|ax_insert|typed），更新 state（own_mru/app_history/counts/耗时）
L4 失败/降级（调用方决定）：
   a) 若是 Gecko 或 dialogNotVisible 且 canType → 剪贴板兜底：保存剪贴板全部 items → 写入 path（标 org.nspasteboard.TransientType + AutoGeneratedType）→ ⇧⌘G → 月度等 0.5s → ⌘A → ⌘V → 等 0.25s → Return → 0.5s 后若 pasteboard.changeCount 未变则恢复原剪贴板
   b) 否则（找不到字段/写入不接受/非标准）→ 剪贴板仍写入 path + 面板 toast：「已复制路径 · 在对话框按 ⇧⌘G 粘贴」
每次按键前重新校验 stillFront/dialog 仍在；任何一步失败立即返回对应枚举并记录原因码
```

- **状态与面板联动**：成功后 `Event::JumpResult{ok, method}` → 面板重置 4s 计时（仍锚定，4s 后收胶囊）。`Jumping` 期间即使心跳看不到对话框也不隐藏（宽限 1.5s）。
- **权限缺失路径**：不尝试 AX/键盘，直接 `L4-b` 剪贴板 + toast「未授权辅助功能，已复制路径」。
- **无对话框场景（热键/状态栏左键）**：单击行 = `NSWorkspace.shared.open(URL(fileURLWithPath: path))`（Finder 打开）；`⌥+点击` 或行右键菜单「复制路径」= 只复制。

### 5.5 自身历史写入

- 每次成功跳转：`state.own_mru[path] = {last_ts: now, app: bundle_id, count += 1}`；`app_history[bundle_id].last_path = path`；`counts[path] += 1`；`jumps` 环形缓冲 200 条（path/app/ts/ok/method/dur_ms）。
- `--stats` 读它：总跳转、成功率、按 App 分布、Top 路径、平均耗时。`state.json` 写入用「写 tmp + rename」原子替换，仅 Worker 发 `Event::StateDirty` 后主线程落盘（≤1 次/跳转）。

---

## 6. 数据源解析规格（SourcesLoader，Worker 内）

通用规则：
- 读法：`CFPreferencesCopyAppValue(key, CFSTR(domain))`（取到即最新、无副作用）→ 失败回退 `plist::Value::from_file`。全部只读。
- 预算：整轮 ≤500ms；单条 bookmark 解码失败即跳过；结果缓存 2s（面板重新显示时若缓存过期才重读；数据源没变就不重建列表）。
- 所有源统一产出 `RawItem { path, display_name, ts_hint: Option<i64>, source: SourceKind, offline: bool }`；`ts_hint` 缺失的源用**数组下标**映射：`ts = now - idx * 3600s`（数组按新→旧）。
- 路径归一：`NSString.standardizingPath` + 去尾 `/`（根 `/` 除外）+ 展开 `~`；`/private/tmp` ↔ `/tmp` 这类用 `URL.resolvingSymlinksInPath` 后比较，但**保留展示原文**。去重用「归一化路径」为键；同一路径多源命中 → 取最大 `base_weight`、最新 `ts`、合并来源标签。

| SourceKind | 域/键 | 类型与解码 | 权重 `base_weight` | 离线/异常 |
|---|---|---|---|---|
| `PanelRecent` | `com.apple.appkit.xpc.openAndSavePanelService` / `NSOSPRecentPlaces` | `array<Data>`，每条 `book` bookmark → `NSURL(resolvingBookmarkData:options:[.withoutUI,.withoutMounting], …)`；`isStale` 保留但仅标注 | **10**（最贴场景） | 解析报错(卷未挂载) → 从原始 blob 的路径分量无法可靠还原 → 标 `offline=true` 并跳过入列（记 debug 日志）；**绝不**尝试挂载 |
| `FinderRecent` | `com.apple.finder` / `FXRecentFolders` | `array<dict{name:String, file-bookmark:Data}>` → 同上解码；`name` 作展示名兜底 | **9** | 单条失败跳过 |
| `FinderGoTo` | `com.apple.finder` / `GoToFieldHistory` | `array<String>` 直接是路径 | **7** | 非绝对路径跳过 |
| `FinderDest` | `com.apple.finder` / `RecentMoveAndCopyDestinations` | `array<String>`（`file://` 百分号编码）→ `NSURL(string).path` | **5** | 非 file URL 跳过 |
| `Own` | `state.json` | 自维护 `own_mru` | **12** | 文件缺失 = 空 |
| `FinderWindow`（可选，P2，默认关） | Finder AX `kAXDocumentAttribute` of `AXWindow` | 新版 Finder 常读不到 → 读不到直接静默关闭此源 | 8 | 拿不到就整体禁用本会话，不降级 AppleScript（不引入 Automation 权限） |

实测对照（本机 2027-01-01）：`PanelRecent` 10 条中 2 条入列、8 条外置卷离线跳过；`FinderRecent` 9 条；`FinderGoTo` 5 条；`FinderDest` 9 条 —— 去重后合并池 ≈ 20+ 条 → 排前 8 展示充足。**这就是「最近去过的深层文件夹」的真材实料**，不是自己造历史。

---

## 7. 排序算法（纯 Rust，可单测）

```
now = epoch_secs()
score(item) =
    item.base_weight                                   # 来源权重（§6，同路径多源取 max）
  + recency_score                                      # 10 * exp(-age_hours / 72)（半衰 3 天）；age 来自 ts_hint 或 own_mru.last_ts；无 ts 用下标推断
  + freq_score                                         # 2 * ln(1 + count_7d)  （只统计 own_mru 跳转计数；7 天窗口按 jumps 环形缓冲算）
  + app_boost                                          # 30 若 item.path == app_history[当前目标 bundle_id].last_path
  + app_affinity                                       # 2 * ln(1 + app_history[bundle_id].path_counts[path])（>0 时）
  + pinned_rank                                        # 置顶：不进分数排序，直接按 pinned[].order 排最前
过滤：banned 命中（归一化路径精确匹配）→ 剔除；offline → 剔除但计数进 "已跳过 N 条离线"
截断：前 max_items（默认 8，配置范围 8..15）；每行附带 source 标签（用于 `--list` 调试，不在 UI 显示）
同分：ts 新者先；再按 path 字典序（稳定可复现）
```

- 排序在 Worker 做，主线程只拿 `Vec<RankedItem>`。当前目标 App 对 `app_boost` 的取值：**仅当有对话框锚定/跳转上下文时**用宿主 App；热键/状态栏呼出时用当前 frontmost App 的 bundle_id（Finder 则无 boost）。
- 频次统计口径写在 `--stats` 输出里，便于验收。

---

## 8. 配置、状态与 CLI

### 8.1 文件位置（全部用户目录）
`~/Library/Application Support/RecentFolderDock/`：`config.json`（用户意图，可手改/CLI 改）、`state.json`（派生历史，可删=清空缓存）、`logs/rfd.log`（≤1MB 轮转 1 份，JSON Lines：`{ts, lvl, ev, ...}`）、`instance.lock`。

### 8.2 `config.json`（默认值即全量）

```json
{
  "version": 1,
  "enabled": true,
  "auto_popup": true,
  "auto_popup_apps_off": [],
  "launch_at_login": false,
  "hotkey": "ctrl+alt+f",
  "max_items": 8,
  "collapse_after_ms": 4000,
  "capsule_hide_after_ms": 30000,
  "panel_width": 340,
  "theme": "auto",
  "confirm_clipboard_fallback": true,
  "pinned": [{"path": "/Users/xtap/Documents/AI", "order": 0}],
  "banned": []
}
```
校验：`max_items∈[8,15]`；`panel_width∈[300,420]`；`hotkey` 解析失败回退默认并记日志；未知键忽略、缺键补默认（前向兼容）。写：`tmp + rename`；损坏的 config → 重命名 `config.json.bad-<ts>` 并用默认值启动（不崩）。

### 8.3 `state.json`（节选）

```json
{
  "version": 1,
  "own_mru": {"<path>": {"last_ts": 1767264000, "app": "com.apple.TextEdit", "count": 3}},
  "app_history": {"com.apple.TextEdit": {"last_path": "<path>", "path_counts": {"<path>": 3}}},
  "counts": {"<path>": 5},
  "jumps": [{"ts":0,"path":"","app":"","ok":true,"method":"ax_value","dur_ms":210}]
}
```

### 8.4 CLI（同一二进制；无 GUI 事件时解析参数后直接退出；不占单实例锁）

| 命令 | 行为 | 退出码 |
|---|---|---|
| `--check` | 自检：OS 版本、bundle 路径、`AXIsProcessTrusted`、四个数据源可达条数、config 校验、state 大小、单实例锁是否被占（打印 holder pid）、热键能否注册（试用后释放） | 0 全通过 / 1 有失败项 |
| `--list [--json]` | 按当前排序打印候选（序号、分数、来源、路径、离线标记）；`--app <bundle_id>` 模拟某 App 上下文 | 0 |
| `--stats [--json]` | 总跳转/成功率/method 分布/平均耗时/Top 路径/按 App 计数/数据源条数 | 0 |
| `--set key=value` | 改 config（点路径支持 `a.b=1`），校验失败报错不改 | 0/1 |
| `--pin <path>` / `--unpin <path>` / `--ban <path>` / `--unban <path>` | 增删 `pinned`/`banned`（归一化后比对；重复幂等） | 0/1 |
| `--reset-state` | 删 `state.json`（清空缓存，可配 `--yes`） | 0 |
| 全局 `--json` | 统一信封：`{"ok":true,"data":{…},"error":null}` / `{"ok":false,"data":null,"error":{"code":"…","message":"…"}}` | — |

CLI 不依赖 GUI 进程运行；写 config 后 GUI 下次事件入口自动读到（T5）。所有 `Err` 必须带人类可读中文消息 + 错误码（供 AI 集成）。

---

## 9. UI 规范

### 9.1 列表面板（Anchored 默认）

```
┌──────────────────────────────────────────┐  宽 340
│ 最近文件夹                 8/20 · 2 离线 │  头 28：hint 11pt 次色 + 右侧统计 10pt
├──────────────────────────────────────────┤  divider 1px
│ 📁 AI 项目                           ①   │  行 38 = 4 + 16 + 1 + 13 + 4
│    …Documents/AI                        │  主 12pt/medium 主色（最后一级名，单行，尾截）
│ ──────────────────────────────────────── │  子 11pt 副色（整路径，中间省略 §9.3）
│ 📁 朋友圈发布包                          │
│    …arlink2-android/share_page/朋友圈发布包│
│ 📁 ARLink                               │
│    …Downloads/ARLink                    │
└──────────────────────────────────────────┘
```
- 行高亮：悬停 `hover` token 圆角 6；选中（键盘）`selected` accent 12% 底；置顶行在主名后加小 `▲`（或 6px accent 竖条在最左）。
- 文件夹图标：`NSWorkspace.icon(forFile:)` 16×16；**网络卷/慢路径用通用文件夹图标**（`icon(for: .folder)`），不触盘；外置卷离线条目不显示（已过滤），计数写头右侧。
- 空态：一行次色文字「还没有可用的最近文件夹 · 用 ⇧⌘G 去过几个目录再试」。
- 滚动：>8 条时视口滚动（滚轮 delta 换 offset，≤ 总条数-8），右侧 2px 细指示条（可选）。
- toast：底部浮层 26px，2.5s 自动消失；成功不弹 toast（面板自己收起即可），失败/降级才弹（如「已复制路径 · 在对话框按 ⇧⌘G 粘贴」）。

### 9.2 三态状态机与计时

```
           DialogAppeared / TrayLeftClick / Hotkey
  Hidden ───────────────────────────────────────────► List
     ▲                                                 │ 4s 无操作 / Esc（List→Capsule 仅计时） / 点击行成功
     │                                                 ▼
     │                                             Capsule（64×18，accent 底，点击→List）
     │                                                 │ 30s（capsule_hide_after_ms=0 则永不） / DialogGone
     └─────────────────────────────────────────────────┘
  任意态：DialogGone（连续 1.5s 不见）→ Hidden；权限撤销/config.enabled=false → Hidden
```
- 4s 计时：`last_interaction` 更新于 指针移动/悬停/滚动/按键/跳转完成；仅 `List` 态计时。
- Capsule 时钟：进入 Capsule 时起算；`capsule_hide_after_ms=0` 禁用隐藏（保留胶囊直到 DialogGone）。
- Floating（无对话框）模式的 List：`canBecomeKey=true` 以收键盘事件；`Esc`→Hidden；失焦（resignKey）→Hidden；同样 4s→Capsule、30s→Hidden。
- Anchored 模式：`canBecomeKey=false`（不夺对话框焦点）；`acceptsFirstMouse=true`（第一下点击直接生效）。

### 9.3 中间省略算法（`ui/text.rs`，纯逻辑 + 注入测宽函数 `measure: &dyn Fn(&str)->f32`）

```
ellipsize(path, avail_px):
  1. full_w = measure(path); if full_w <= avail_px → path
  2. 目标：head(≈35%) + "…" + tail(≈65%)，且 tail 起点对齐到最近的 '/' 之后（保住最后一级完整目录名）
  3. 先保最后一段 name = path 的 last component：
       tail = name；若 measure("…" + tail) > avail_px → 该 name 本身超宽：对 name 做通用二分中省略（不保整段，退化为 头35/尾65 字符二分）
  4. 否则从 len(tail) 起逐步向左纳入前一层父名（tail = parent + "/" + tail），每次能放下就纳入，放不下停 → 得到最大可容 tail（整段对齐）
  5. 剩余宽度 = avail_px - measure(tail) - measure("…")；在 head 前缀里用二分查最长能放下的前缀（按 char 边界，不切 emoji/组合符）
  6. 输出 head + "…" + tail；再保险 measure 一次 ≤ avail（超则缩 head 一格）
```
- 主行（最后一级名）单独用「尾截」：放不下时二分保留前缀 + "…"（先保名称可读性）。
- 单测：给定等宽假 measure（每字符 1 单位）覆盖：中文、空格、超长中文末段、根目录、末尾带 `/`、emoji；真实宽度用 `NSAttributedString.size()`（objc2-app-kit），在 12pt/11pt PingFang SC 下验证。

### 9.4 主题与图标

| token | Light | Dark | 用途 |
|---|---|---|---|
| `panel_bg` | `NSVisualEffectView(material:.popover, blending:.behindWindow, state:.active)` + 叠 `#FFFFFF99` | 同材质（系统自动）+ 叠 `#1C1C1E66` | 面板底（圆角 10、masksToBounds、`hasShadow=true`） |
| `text_primary` | `#1D1D1F` | `#F5F5F7` | 主名 |
| `text_secondary` | `#6E6E73` | `#A1A1A6` | 副路径/统计 |
| `hover` | `#0000000D` | `#FFFFFF14` | 行悬停 |
| `selected` | accent 12% | accent 14% | 键盘选中 |
| `accent` | `NSColor.controlAccentColor`（默认 `#007AFF`） | 同（跟随系统强调色） | 胶囊底、置顶竖条、选中描边 |
| `divider` | `#00000012` | `#FFFFFF1A` | 头/行分隔 |
| `warn` | `#C93400` | `#FF9F0A` | 离线提示/失败 toast |
| `capsule_bg / fg` | accent / `#FFFFFF` | 同左 | 胶囊 |

- 深浅色：`NSVisualEffectView`/`NSColor.labelColor` 类语义色自动跟系统；自绘颜色用 `NSColor name:dynamicProvider` 包两套，`viewDidChangeEffectiveAppearance` 里 `setNeedsDisplay`。
- 菜单栏模板图标：`NSImage isTemplate=true`（18pt），系统自动反色；自制生成规则见 §3.2。

### 9.5 交互表

| 输入 | Anchored（有对话框） | Floating（无对话框） |
|---|---|---|
| 单击行 | 跳转（§5.4） | Finder 打开该文件夹 |
| ⌥+单击行 / 行右键 | 复制路径 / 菜单：置顶·取消置顶 / 屏蔽 / 复制路径 / 在 Finder 中显示 | 同左（单击行为除外） |
| 悬停 | 行高亮 + 重置 4s | 同 |
| 滚轮 | 滚动（>8 条） | 同 |
| ↑ ↓ Enter Esc | 支持（Anchored 需先点击面板获得焦点？**不做**——Anchored 模式接受屏幕键盘事件会干扰对话框输入；键盘导航只在 Floating 与热键呼出的面板启用） | ↑↓ 选中、Enter 打开、Esc 关闭、1–9 直选 |
| 点击胶囊 | List | List |
| 右键面板背景 | 菜单：置顶/屏蔽当前项? 不做；仅「隐藏」 | 同 |

> 取舍说明：Anchored 态禁止键盘拦截是安全红线（不能跟对话框抢键入）；键盘快选只在用户主动呼出的 Floating 面板提供。

---

## 10. 系统集成

### 10.1 状态栏（`tray.rs`，`tray-icon 0.29`）
- 构建：`TrayIconBuilder::new().with_icon(template_icon).with_icon_templated(true).with_tooltip("最近文件夹快跳").with_menu(menu).with_menu_on_left_click(false).with_menu_on_right_click(true).with_autosave_name("RecentFolderDock")`。
- 菜单（`muda`，固定 4 项，顺序与总白皮书 FR5 一致）：`呼出浮窗`（左键同效，显示 Floating List）｜`自动弹出`（`CheckMenuItem`，读/写 `config.auto_popup`）｜`开机自启/登录时启动`（`CheckMenuItem`，读/写 `launch_at_login` 并实际注册/注销，失败回滚勾选 + 日志）｜分隔线｜`退出`（`NSApp.terminate(nil)`；`applicationWillTerminate` 里 `tray.set_visible(false)` 再释放）。
- 左键事件：`TrayIconEvent::Click{button:Left, button_state:Up, rect,..}` → `Event::TrayLeftClick{rect}`。坐标 `rect` 为物理像素，除以 `backingScaleFactor` 换点。

### 10.2 全局热键（`hotkey.rs`，`global-hotkey 0.11`）
- 主线程创建 manager 并 `register`；解析 `ctrl+alt+f` → `Modifiers::CONTROL|ALT` + `Code::KeyF`；`HotKeyState::Pressed` → `Event::Hotkey`。注册冲突（如被占用）→ `--check` 报 FAIL、面板 toast 提示、右键菜单「呼出浮窗」仍可用。改配置后下次启动生效（P4 再做热重注册）。

### 10.3 登录自启（`launch.rs`）
- macOS ≥13：`SMAppService.mainApp.registerAndReturnError`（路径 `objc2-service-management`；需 `.app` 在稳定位置，建议 `/Applications`）；状态查询 `SMAppService.status`；用户可能在「系统设置→登录项」里关掉 → 以 `status` 为准回读，勾选态永远从真实状态渲染；注册失败（常见：路径在 Downloads 被 Gatekeeper/隔离限制）→ 弹一次说明并回滚。
- macOS 12 回退：写 `~/Library/LaunchAgents/com.startap.recentfolderdock.plist`（`ProgramArguments=[<app>/Contents/MacOS/recentfolderdock]`、`RunAtLoad=true`、不设 `KeepAlive`，这样菜单「退出」能真正退出且不复活）+ `launchctl bootstrap gui/$UID`；注销则 `bootout` + 删 plist。（总白皮书允许 `~/Library/LaunchAgents`。）

### 10.4 单实例（`single_instance.rs`）
- 启动（无 CLI 参数且非 `--check` 等）→ `open(O_CREAT)` `instance.lock` + `flock(LOCK_EX|LOCK_NB)`；失败 → 打印「已在运行 (pid=N)」退出 0，不弹窗不打扰。

### 10.5 日志
- `logs/rfd.log` JSONL：检测/跳转每一步 method 与耗时、AX 错误码、降级原因、配置变更、权限变化；1MB 轮转 1 份。默认 INFO；`RFD_LOG=debug` 开 DEBUG（含 AX 树扫描节点数、事件码）。这是「禁用盲猜式 debug」的落点：所有关键决策进日志，`--check` 可导出最近 50 行。

---

## 11. 权限与隐私

- **唯一权限：辅助功能（Accessibility）**。首启（无权限）：
  1. 直接调 `AXIsProcessTrustedWithOptions({kAXTrustedCheckOptionPrompt: true})` 弹系统引导（把 app 加进列表并带开关引导）；
  2. 同时在 Floating 面板顶部显示一条提示条：「需开启辅助功能才能自动识别对话框、一键跳转 · [打开系统设置] [我已开启，重试]」；打开系统设置用 `NSWorkspace.open("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")`；
  3. 点击重试 → 重新 `AXIsProcessTrusted()`；为 true 立即 `ensureWatching()`。
- 权限被撤（运行中）：心跳发现 false → 拆 observer、面板隐藏、toast 提示；恢复后 `ensureWatching()` 重挂，无需重启。
- 未授权时的功能矩阵：状态栏左/右键 ✅；热键呼出 Floating 列表 ✅（自然打开 Finder）；有对话框时仍会浮出（CGWindowList 检测不依赖 AX）但跳转只走「复制路径 + 提示」❌一键跳转。
- 不联网：不引入任何 HTTP 客户端/不写更新检查；不申请 Apple Events（无 Automation）；不写系统目录（只写 `~/Library/Application Support/RecentFolderDock/` 与 `~/Library/LaunchAgents` 回退项）；Sandbox 关闭（`com.apple.security.app-sandbox` 不设）；不注入任何进程（AX/CGEvent 都是公开 API 外置调用）。
- 首次运行 `tccutil reset Accessibility com.startap.recentfolderdock` 提示：开发期每次重新 ad-hoc 签名后系统会要求重新勾选（TCC 绑签名）；写进 README 开发说明。

---

## 12. 构建、打包、发布（引用既有技能，不另起炉灶）

| 项 | 做法 | 依据 |
|---|---|---|
| release profile | `opt-level="z"`（先试）/ `"s"`、`lto=true`、`codegen-units=1`、`panic="abort"`、`strip="symbols"` | `rust-cross-platform-packaging §2`；体积优先，性能无压力（纯 UI/IO 小工具） |
| 目标架构 | `aarch64-apple-darwin` + `x86_64-apple-darwin` → `lipo -create` 通用二进制（`mac-app-packaging` §通用二进制；x86_64 用 `-C target-cpu=x86-64-v3` 需评估兼容，保守用默认 target-cpu） | `rust-cross-platform-packaging §3` |
| Bundle | `RecentFolderDock.app/Contents/{MacOS/recentfolderdock, Resources/{AppIcon.icns, menubar/*.png, 首次打开必看-最近文件夹快跳.txt}, Info.plist}` | `rust-master-workflow §1` |
| Info.plist 关键键 | `CFBundleIdentifier=com.startap.recentfolderdock`、`CFBundleExecutable=recentfolderdock`、`CFBundleName=最近文件夹快跳`、`CFBundleDisplayName=最近文件夹快跳`、`CFBundleShortVersionString=0.1.0`、`CFBundleVersion=1`、`CFBundleIconFile=AppIcon`、`CFBundlePackageType=APPL`、`LSUIElement=true`、`LSMinimumSystemVersion=12.0`、`NSHighResolutionCapable=true`、`LSApplicationCategoryType=public.app-category.utilities` | 技能铁律（不带后缀）；LSUIElement 正是菜单栏 App 所需（无 Dock 图标） |
| 签名 | `codesign --force --deep --sign - RecentFolderDock.app`；`xattr -cr`；`ditto -c -k --keepParent` 出 zip | `rust-master-workflow §8` / R5 |
| 小白说明 | zip 根放 `首次打开必看-最近文件夹快跳.txt`，含：首次被拦（右键打开/系统设置仍要打开/`xattr -dr`）、**如何开辅助功能（系统设置→隐私与安全性→辅助功能 勾选）**、升级后需重新勾一次、支持 macOS 12+ | R1 + §11 |
| 版本号 | 一处 `Cargo.toml version` + `build.rs` 注入 `RFD_VERSION` 写 Info.plist，`--check` 输出版本；避免三处手改 | `rust-master-workflow §7.3 #8` |
| 命名 | 应用名：最近文件夹快跳（RecentFolderDock）；二进制 `recentfolderdock`；CLI 别名可建 `rfd` 软链 | — |

---

## 13. P0 真机探针清单（未验证项，进 P1 前必须过）

> 本会话 shell 没有辅助功能权限，AX 链路只完成了「API 在、开源方案同款已验证」，**以下 8 条必须在有权限的 .app 里实测**（提供 `--probe ax` 子命令打印结果，落 `logs/probe.log`）。

| # | 待验证 | 验证方法 | 失败时的 Plan B |
|---|---|---|---|
| V1 | 本机 macOS 27 上，打开面板时 `CGWindowList` 第一项 owner 含 `openandsavepanel` | TextEdit ⌘O 打开面板 + `--probe ax` 打前三窗 owner/pid/bounds | 若 macOS 27 改了进程名：改为「first window owner ∉ 前台App 且 owner 窗口中心位于前台App 窗口内」或回退 AX identifier 判定（`open-panel`） |
| V2 | 宿主 App 的 `AXFocusedUIElement` 可达 `open-panel` 祖先 | `--probe ax` 打印 focused 元素 role/identifier/祖先 identifier 链 | 回退 Peekaboo 路线（`AXUIElementCreateApplication(servicePid)` 查服务进程窗口树 + `PathTextField` 直填） |
| V3 | 折叠态/展开态面板，⇧⌘G 都能弹出 `GoToWindow`+`PathTextField` 且聚焦 | 两种状态各测 3 次 | 若折叠态不接受：先 AXPress disclosure（"显示详细信息"）再跳；或改走 PathTextField 直填（Peekaboo） |
| V4 | `AXValue` 直填中文+空格+超长路径回读一致 | 用 `~/Documents/AI/…` 长路径测 | 退 `AXSelectedText` 插入 → 再退 Unicode 打字 |
| V5 | Return 后字段失焦（小窗收起）判断稳定 | 12×100ms 轮询日志 | 延长到 2s；或同时看 GoToWindow 是否从树里消失 |
| V6 | 我们的 `NSPanel(.nonactivatingPanel, canBecomeKey=false)` 点击后焦点仍在对话框，随即跳转成功 | 面板弹出→点击行→打印 jump 日志 | 若点击夺焦：`NSApp.preventWindowOrdering`? → 改为 Floating 同款流程前先 `NSApp.hide` 自己再发按键；或使用 CGEvent 点击而不让面板成为 key（检查 `becomesKeyOnlyIfNeeded`） |
| V7 | `tray-icon 0.29` 左键事件 / 右键菜单在 macOS 27 正常；模板图标深浅色正常 | 手点 10 次 + 深色切换 | 回退 objc2 直写 `NSStatusItem` + `NSMenu`（~150 行） |
| V8 | ad-hoc 签名的 .app（放 `/Applications`）能 `SMAppService.mainApp.register` 成功 | `--check` 试注册→注销 | 直接统一走 `~/Library/LaunchAgents` 方案（macOS 12/13+ 都用），删掉 SMAppService 分支 |

另：进程 `AXIsProcessTrustedWithOptions` 弹框在 ad-hoc 签名下可能点名「recentfolderdock」而不是「最近文件夹快跳」的显示名——可接受，小白说明里写明。

---

## 14. 阶段计划（每阶段可独立验收，不边做边改）

| 阶段 | 交付 | 验收（必须真实跑通） |
|---|---|---|
| **P0** 探针 | `--probe ax` + 本文件 §13 八条结果写回 `docs/probe-report.md` | V1–V8 全部有结论（过或触发 Plan B） |
| **P1** 骨架 | `.app` 壳 + 状态栏（左/右）+ 热键 + Floating 面板三态 + 自维护 MRU + `--check/--list/--set/--pin/--ban/--stats` + config/state | 菜单栏手点左键出面板、右键 4 项、退出后 `ps` 无进程、图标消失；`--check` 全绿；`cargo test` 覆盖排序/省略/配置/CLI |
| **P2** 数据源 | SourcesLoader 四源 + bookmark 解码 + 去重归一 + 排序接入 + 离线处理 + 离线卷标灰计数 | `--list --json` 能列出本机 20+ 条含深层路径；拔掉 XTAP1T 时无卡顿、计数正确 |
| **P3** 自动弹出+跳转 | Watcher + DialogProbe + 锚定 + JumpExecutor 三级链 + canType + 回读 + 兜底 toast + 宽限 1.5s + 防连点 + 日志 | 总白皮书 §七 中「自动弹出/长路径/快捷键」Mac 用例通过；四类宿主（TextEdit 原生 sheet、Safari 上传、Chrome 上传、Electron/VS Code）各跳 3 次 ≥2 成功；收起态/展开态都过；连点 2 下不出错 |
| **P4** 收尾 | 登录自启、深浅色随系统、权限引导条、`--stats`、打包（通用二进制+icns+小白说明+ad-hoc）、Release Notes 中英 | §15 全矩阵通过；zip 在另一台/新用户目录解压首次打开可走通 |

---

## 15. 验收矩阵（macOS 版，逐条可测）

| 维度 | 用例 | 通过标准 |
|---|---|---|
| 状态栏 | 左键 / 右键 ≥10 次，含「退出」 | 左键出 Floating 列表；右键菜单 4 项、勾选与 config 一致；退出后进程消失、图标消失、重开无双图标 |
| 菜单勾选 | 切换「自动弹出」「登录时启动」 | 磁盘 config/真实登录项同步变化；重启后勾选态正确；登录项被用户在系统设置关掉后菜单显示真实状态 |
| 对话框检测 | TextEdit(⌘O/⌘S)、Safari 上传、Chrome 上传、VS Code 打开文件夹、PDF 应用另存 | 面板在对话框下方 8px 处浮出，不越界不遮控件；关闭对话框即消失；不闪（宽限生效） |
| 折叠/展开态 | 面板处于精简态 / 详细信息态 | ⇧⌘G 两态均能跳转 |
| 跳转 | 中文+空格+超长目录，4 类宿主各 3 次 | 对话框目录切到目标，文件名/按钮未被误触；≥2/3 成功且失败必有 toast 或复制兜底，日志有 method |
| 降级 | 撤销辅助功能权限 | 面板仍可浮出（检测不依赖 AX）；点击→剪贴板+toast；重授权后无需重启恢复一键跳转 |
| 长路径 | 中文+空格+超长；极长末级名 | 主行尾截、副行中间省略、最后一级名称完整可见（假 measure 单测 + 真机目视） |
| 多屏/DPI | Retina + 外接屏、副屏放对话框、屏幕缩放 | 面板贴对屏、坐标不偏、不越界；翻转逻辑正确 |
| 深浅色 | 系统切换外观 | 面板即时跟随（无需重启/重开） |
| 自动弹出开关 | config/菜单关掉 | 对话框打开不再浮出；热键仍可用 |
| 快捷键 | `⌃⌥F` 无对话框呼出；浮动模式下 ↑↓/Enter/1–9/Esc | 键盘导航符合 §9.5；与系统/占用冲突时 `--check` 报出 |
| 热键不冲突 | 注册一个已占用组合 | 不崩溃，提示冲突，其余功能正常 |
| 资源 | 空闲 10 分钟；连续 50 次弹窗 | 空闲 CPU ≈0%（活动监视器/`top` 采样均值 <0.3%）；`phys_footprint ≤35MB`；50 次后无句柄增长（`lsof -p` 对比） |
| 稳定性 | 强杀（`kill -9`）后重启；连续 28 次弹窗；宿主 App 无响应时 | 重启无双图标；宿主无响应时面板/菜单不卡（AX 超时退避生效）；`logs` 可查 |
| 构建 | `cargo fmt --check && cargo check && cargo clippy --all-targets -- -D warnings && cargo test && cargo build --release` | 全绿零警告；二进制体积实测记录 |
| 分发 | 通用二进制、`codesign -dv`、zip 内含小白说明、另一用户目录解压首次打开 | 首次走右键/系统设置可开；辅助功能按 §11 引导可开；x86_64 切片在 Rosetta/Intel 可启动（至少 `lipo -info` 确认） |

---

## 16. 风险与已知限制（写清楚，不藏）

1. **macOS 27 是全新大版本**：Apple 随时可能改 `openAndSavePanelService` / AX identifier → P0 先验 V1–V3；Plan B 已备（回退 AX identifier / Peekaboo PathTextField 路线）。
2. **Gecko 系（Firefox/Thunderbird）**：AX 看不到其对话框内部，只能 CG 识别浮窗 + 按键兜底剪贴板法，不保证 100%（Hopsheet 同）；Java/自绘对话框（少数专业软件）同样降级为「复制路径 + 提示」，不弹错误框。
3. **权限签名绑定**：ad-hoc 签名 → 每次重新构建/更新版本需用户在辅助功能里重新勾选（系统行为），小白说明与 README 明示；要免此痛需付费 Developer ID（当前不做）。
4. **辅助功能权限在受管机（MDM）可能被禁**：此时工具退化为「热键/菜单栏 + 复制路径」，仍可用。
5. **非标准 NSOpenPanel 变体**（自定义 accessory 覆盖字段、非 AppKit 面板）：P3 验收会覆盖主流 4 类；长尾按「失败必有可见提示」兜底。
6. **排序数据源无时间戳**：`NSOSPRecentPlaces`/Finder 三键均无时间戳，靠数组顺序推断，跨重启后顺序仍可靠（系统维护 MRU 顺序），但「精确时间」不可得——只影响 recency 分数精度，不影响功能。
7. **不做自动更新/不联网**：新版本靠手动发 zip；`--check` 不查更新。

---

## 附录 A：官方/参考链接

- Apple：`NSOpenPanel`（macOS 10.15+ 面板由独立进程绘制）https://developer.apple.com/documentation/appkit/nsopenpanel
- Apple：`AXNotificationConstants.h`（`kAXSheetCreatedNotification` 等；本机 SDK 实查）
- Hopsheet（MIT）：https://github.com/jackie30O7/Hopsheet —— `Sources/Watcher.swift` `DialogFinder.swift` `Jumper.swift` `Sidebar.swift` `ScreenFit.swift`
- Right Folder（MIT）：https://github.com/stanczykwyatt/right-folder
- Peekaboo（openclaw/Peekaboo）：`Services/UI/DialogService+FileDialogNavigation.swift`、`DialogElementClassification.swift`
- QuickPane（GPL-3.0，仅思路）：https://github.com/lso2/QuickPane
- crates：`tray-icon 0.29.0` / `global-hotkey 0.11.0` / `objc2 0.6.5` / `objc2-*-0.3.2` / `plist 1.11.1` / `lexopt 0.3.2` / `fs2 0.4.3`
- 本机实测脚本：`recent-folder-dock/probes/*.swift`

## 附录 B：本机探针输出原文摘录（2027-01-01）

```text
# probes/probe.swift（NSURL bookmark 解码）
== FXRecentFolders (9)
 - ARLink -> /Users/xtap/Downloads/ARLink
 - 应用工具 -> /Users/xtap/Desktop/应用工具
 - 应用程序 -> /Applications
 - 课件 -> /Users/xtap/Documents/课件
 - 朋友圈发布包 -> /Users/xtap/Documents/AI/arlink2-android-from-cloud/arlink2-android/share_page/朋友圈发布包
 - Downloads -> /Users/xtap/Downloads
 - covers -> ...
 - dist -> ...
 - 文稿 -> /Users/xtap/Documents
== NSOSPRecentPlaces (10)
 - /Users/xtap/Downloads/ARLink  [stale]
 - /Users/xtap/Documents/AI
 - ERR: NSCocoaErrorDomain Code=4 "The file doesn't exist." ×8（均为未挂载卷 XTAP1T / Ventoy）

# probes/ud.swift（跨域读取）
suite openAndSavePanelService NSOSPRecentPlaces count: 10
finder FXRecentFolders: 9 GoToFieldHistory: 5

# probes/win.swift（无录屏权限 CGWindowList）
owner=WorkBuddy pid=43700 bounds=0,30 1440x786
owner=访达 pid=3586 bounds=0,30 1440x799
owner=访达 pid=3586 bounds=186,84 920x492

# probes/sym.swift（SF Symbols）
folder.clock missing / folder.badge.clock missing / clock.arrow.circlepath OK
```
