# 最近文件夹快跳 · RecentFolderDock

![选文件的时候，别再一层层点](docs/mac/cover.jpg)

> 上传一张图、打开一个文件，弹窗一出来，最近去过的文件夹就贴在窗口旁边。点一下，直接进。

**Windows 10 / 11 · macOS 12 以上（含 27.3）｜Rust 单文件｜不联网｜不往别的软件里塞东西｜免费**

---

## 它替你省掉哪几步

找文件最烦的不是点开，是每次都从「此电脑」或者「个人收藏」一层层往下翻。翻到了，还得回对话框把路径贴进地址栏；下一次再来，又从头翻一遍。

它认出你正在用的「打开 / 保存 / 上传 / 添加本地文件」窗口，在窗口**外侧**浮出一小条最近文件夹。顺序照着真实使用情况排：刚去过的在最前面，后面跟着常用的，最多 15 条。长路径中间自动省略，字看得清；浅色深色跟着系统走。

![贴窗外侧，不挡住文件列表](docs/mac/scene.png)

点一条，对话框直接切过去。万一某个软件把地址栏锁住了，它就把路径复制到剪贴板，提示你按 `⌘V` / `Ctrl+V`，不会一声不吭地失败。

没人动它，4 秒后缩成一小条贴在屏幕边上，再过 30 秒自己收起；点一下小条随时展开。

![列表态](docs/list.png) ![胶囊态](docs/pill.png)

macOS 版界面：

![macOS 浅色列表](docs/mac/list-light.png) ![macOS 深色列表](docs/mac/list-dark.png) ![macOS 胶囊态](docs/mac/capsule.png)

---

## 怎么装

**Windows**：下载 [release/最近文件夹快跳.exe](release/最近文件夹快跳.exe)，双击就跑。不用安装、不用注册、不用管理员权限。想开机自启，托盘右键里开。

**macOS**：下载 [release/最近文件夹快跳-v0.1.0-macOS.zip](release/最近文件夹快跳-v0.1.0-macOS.zip)，解压后把 `RecentFolderDock.app` 拖进「应用程序」，双击打开。第一次打开，顶部菜单栏会出现一个实心文件夹图标，说明它已经起来了；把「首次打开必看.txt」也一并看一眼。

macOS 版有菜单栏图标，不占 Dock。运行起来之后，任何软件的打开、保存、上传窗口弹出来，它都会自动贴过去。单独想看列表，按 `Control + Option + F`，或者点菜单栏那个文件夹图标。展开后 30 秒没动，就缩回一小条。

| 操作 | Windows | macOS |
|---|---|---|
| 随时唤出列表 | `Ctrl + Shift + F` | `Control + Option + F` 或点菜单栏图标 |
| 选一条 | 点一下，或 `↑` `↓` 后回车 | 点一下 |
| 收起 | `Esc` 或点 `×` | 点空白处，或 4 秒缩成胶囊、30 秒自动收起 |
| 退出 | 托盘右键「退出」 | 菜单栏「退出」 |

---

## 关于权限，说点大白话

**Windows 版不用开任何权限。** 它只读系统本来就已经记下的最近打开目录，不装驱动、不注入 DLL、不改资源管理器。

**macOS 版要开一次「控制权限」，原因很简单**：要点一下就替你把路径填进别的软件的窗口，系统得允许它「操作那个 App」。苹果从 macOS 27.3 起把这个权限放进了

> 系统设置 → 隐私与安全性 → **系统与 App 保护覆盖**

找到「最近文件夹快跳」，点旁边的 ⓘ，选「随时」或「先询问」，再把常用软件（比如 WorkBuddy）勾上。想省心，也可以选「允许控制整台 Mac 和所有 App」，之后所有软件的打开窗口都能一键跳。

注意：旧的「辅助功能」页在 27.3 里是给读屏器等辅助技术用的，普通工具加在那里不生效。如果按了没反应，先看浮窗顶上有没有一条橙色提示；也可以点菜单栏的「控制权限设置…」直接跳到正确页面。

**没授权也能用**：它会把路径复制到剪贴板，你在上传窗口按 `⇧⌘G` → `⌘V` → 回车，一样能到，只是多按两下。

**为什么要开登录项**：开机就位，弹窗一开不用等。不想要的话，在系统设置 → 通用 → 登录项与扩展里关掉即可。

---

## 会不会被别人利用？它到底拿走什么？

一句话：**它不联网，也不读你的文件。**

- 没有网络请求代码，不上传路径、不上传文件名、不上传任何内容；断网、拔网线照样用。
- 只读系统已经记好的最近文件夹清单（Windows 的 `OpenSavePidlMRU`、macOS 的 `NSOSPRecentPlaces` 与 Finder 最近位置），再加自己记的跳转历史。不扫描硬盘，不打开、不读取、不修改任何文件内容。
- 配置只写在本机：Windows 在 `%APPDATA%\RecentFolderDock\`，macOS 在 `~/Library/Application Support/RecentFolderDock/`。里面只有目录路径和几条计数，没有文件内容。
- 不往别的软件里注入 DLL / 插件，不 hook 系统，不改注册表里除了自己配置以外的东西。
- 权限只在你点「允许」之后才生效；不给权限，它就退化成「复制路径」，不闹脾气。

所以它不是那种「装完就把你电脑翻一遍」的工具。源码全在这个仓库里，可以自己翻一遍再决定要不要用。

---

## 给脚本和 AI 用的接口

macOS 版提供 `--json` / `--jump` / `--demo` 和 MCP stdio（`--mcp`，11 个工具），AI 可以直接调用全部功能。

```bash
# macOS（在 macos/ 目录 cargo build --release 后）
target/release/recentfolderdock --check --json
target/release/recentfolderdock --list --json
target/release/recentfolderdock --jump "/Users/me/Downloads" --json
target/release/recentfolderdock --mcp
```

Windows 版没有控制台，结果写在 `%LOCALAPPDATA%\RecentFolderDock\cli_result.txt`：

```bat
最近文件夹快跳.exe --check       :: 自检
最近文件夹快跳.exe --list        :: 与浮窗同源的排序列表
最近文件夹快跳.exe --diag        :: 窗口枚举耗时与 MRU 统计
最近文件夹快跳.exe --pin "D:\工作\项目"   :: 置顶
最近文件夹快跳.exe --ban "D:\私人"        :: 不显示
最近文件夹快跳.exe --exit        :: 关闭运行中的实例
```

---

## 自己编译

Windows（根目录，`cargo build --release`，需要 Rust MSVC 工具链）：

```bat
cargo build --release
```

macOS（`macos/` 目录，需要 Xcode Command Line Tools）：

```bash
cd macos
cargo build --release
bash scripts/build_mac.sh
```

产物在 `macos/dist/最近文件夹快跳/RecentFolderDock.app` 与同名 zip。

---

## 目录说明

| 路径 | 内容 |
|---|---|
| `src/`、`Cargo.toml`、`release/最近文件夹快跳.exe` | Windows 版（v4.1） |
| `macos/` | macOS 版完整源码、打包脚本、说明与设计文档 |
| `release/最近文件夹快跳-v0.1.0-macOS.zip` | macOS 可直接安装的应用包 |
| `assets/mac/` | macOS 应用图标（icns / 1024 PNG） |

## macOS 图标规范（v3.0.1 起）

本仓库 `assets/mac/recent-folder-dock-icon.icns` 由系统 `iconutil` 从 1024×1024 不透明正方形 PNG 生成完整 10 档，已用 `iconutil -c iconset` 反解验证 10/10 档齐全。

- Apple 官方 App Icon 规范：1024×1024 正方形、不透明无 alpha、不预裁圆角（系统遮罩生成圆角）、sRGB/Display P3。
- ICNS chunk `size` 必须 = payload 长度 + 8 字节头（Apple 官方定义）；16×16/32×32 用 `ic04`/`ic05` 未压缩 ARGB 绕开 `icp4`/`icp5` PNG 已知花屏。
- 菜单栏图标是 `NSImage` 模板图（`isTemplate = true`），不用 `.icns` 或彩色 App 图标。


| `docs/mac/` | macOS 界面截图、场景图与封面 |
| `share_page/` | 分享页 |
| `最近文件夹快跳_设计白皮书.md`、`macos/WHITEPAPER-macOS-v1.0.md` | 两平台设计白皮书 |
| `macos/IMPLEMENTATION-v0.1.0.md` | macOS 实际实现口径与 27.3 权限适配记录 |

## 版权

Copyright © 2027 星TAP实验室 <cscb603@qq.com> · MIT License
