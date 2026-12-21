# ClipboardX 截图与贴图功能研发方案（macOS 优先 · Win/Linux 顺带）

> **定位**：极速、离线、原生的截图与贴图闭环。视觉手感与主流程对标 **Shottr + Snipaste**，标注交互吸收 **Flameshot**，架构解耦借鉴 **Ksnip**，并深度复用 ClipboardX 现有的 `PinStickerView`、`ColorLoupe`、`cbx-ocr` 与 14-Crate 三层同异分离架构。
>
> **用途**：本文档为可直接交给外部 Agent 分阶段执行的完整技术方案与提示词（Prompts）包。**注意**：若要合入主干，可在开发完成后视仓库文档策略保留或清理本文件。

---

## 1. 项目现状与可复用基建

ClipboardX 已经具备截图与贴图最核心的一半底层基建，**无需推倒重来，也严禁新增 Crate**：

| 现有模块 | 真实路径 | 可直接复用的能力 |
| :--- | :--- | :--- |
| **桌面贴图窗口** | `crates/cbx-app/src/shell/pin_sticker.rs`、`crates/cbx-app/src/shell/sticker_view.rs` | 无边框置顶窗、滚轮缩放、透明调节、悬停工具条、一键 OCR、一键复制、双击关闭、显式 GPU 纹理释放 |
| **窗口角色注册表** | `crates/cbx-model/src/window_roles.rs` | 已定义 `WindowRole::PinSticker`、`WindowRole::ColorLoupe` 与 `NativeWindowHandle`，可扩展 `WindowRole::ScreenshotOverlay` |
| **像素级取色放大镜** | `crates/cbx-app/src/shell/color_loupe.rs` | 截图时的光标放大镜 + 按 `C` 复制 HEX/RGB 可直接复用其渲染与采样链路 |
| **零编码直显与 GPU 回收** | `crates/cbx-app/src/image_registry.rs` | `CachedGpuImage::from_bgra_image` 可将截屏原始 BGRA8888 缓冲直接送入 GPUI `RenderImage`（跳过 PNG 编解码，实现 < 30ms 开屏）；`release_gpu_image` 负责显式释放图集纹理 |
| **纯安全跨端显示契约** | `crates/platform/cbx-platform-shared/src/display.rs` | `DisplayBackend` 与像素网格解码/虚拟桌面负坐标裁剪算法 |
| **三端原生显示后端** | `crates/platform/cbx-platform-macos/src/display.rs`、`crates/platform/cbx-platform-win/src/display.rs`、`crates/platform/cbx-platform-linux/src/common/display.rs` | macOS `CocoaMultiDisplaySpace` 异构 Retina 2x / 外接 1x 映射、Windows GDI `BitBlt` + RAII Guard（`ScreenDcGuard`/`MemoryDcGuard`/`DibSectionGuard`）、Linux X11 `XGetImage` 边界裁剪 |
| **离线 OCR 与能力门控** | `crates/cbx-ocr`、`crates/cbx-model/src/capabilities.rs` | macOS Vision 原生 OCR 与三态 `CapabilityState` 门控体系 |
| **双进程保活判定** | `crates/cbx-app/src/shell/effect_executor.rs` | 已存在 `has_pin_stickers: !shell.pin_stickers.is_empty()` 保护，可扩展活动截图遮罩保活 |

---

## 2. 竞品参考与设计取舍

面向 **macOS 优先、其他端顺带** 的目标，结合以下 4 个指定参考项目及 2 个补充标杆的取舍如下：

| 参考项目 | 定位与特点 | 最值得吸收的精华 | 明确不要照搬的部分 |
| :--- | :--- | :--- | :--- |
| **Shottr** ⭐<br>*(macOS 闭源，首选 UX 标杆)* | macOS 极致轻量截图天花板 | • **0 延迟冻结开屏**与克制原生美学<br>• **原地 1:1 贴图（Pin）** + 滚轮缩放/调透明度<br>• **Spotlight 聚光灯**（暗化周围高亮重点，效果高级且实现简单）<br>• 像素标尺、原生 Vision OCR、极简键位 | 前期不要做滚动长截图（跨应用拼接坑深、投入产出比低） |
| **Flameshot**<br>*(C++/Qt 开源)* | 跨平台标注交互标杆 | • **选区旁悬浮工具栏** + **滚轮直接改画笔粗细/字号**<br>• 全矢量标注对象（画完可拖动/删除/撤销）<br>• **序号气泡 ①②③** 自动递增 | 偏重的 Qt 风格与较弱的贴图体验 |
| **eSearch**<br>*(Electron 开源)* | 国内全能型截图+OCR+贴图 | • **截图 → OCR / 贴图 / 取色**一体化链路（与 ClipboardX 高度契合）<br>• 贴图鼠标穿透、贴图上二次标注、贴合中文键位习惯 | Electron 内存开销与大杂烩功能（内置搜索/翻译/录屏会拖垮轻量定位） |
| **Ksnip**<br>*(C++/Qt 开源)* | 模块化架构代表 | • **把「抓屏」与「标注引擎（`kImageAnnotator`）」彻底解耦**：同一套标注引擎可同时复用于截图遮罩、贴图二次编辑、以及后续剪贴板历史图片右键标注 | 截完弹独立大编辑器窗口的传统流程（打断心流） |
| **Snipaste**<br>*(补充标杆)* | 交互鼻祖 | • `F1` 截 / `F3` 贴、原地“撕下来”的贴图手感<br>• 方向键 1px 微调选区、`Shift+方向键` 1px 改宽高、窗口自动吸附 | 闭源黑盒扩展方式 |
| **Satty**<br>*(Rust 开源补充)* | 纯 Rust 截图矢量标注器 (`gabm/Satty`) | • 纯 Rust 标注状态机、箭头/高亮/马赛克/文字/Undo 栈与离屏光栅合成参考 | 不直接照搬其 Linux/GTK 依赖栈 |

---

## 3. 仓库架构铁律与开发红线

外部 Agent 在编写任何代码前，必须严格遵守以下仓库契约（违背任意一条都会被 `crates/cbx-model/tests/architecture_axioms.rs` 机器门禁直接拦截）：

1. **工作区锁定 14 个 Crate**：严禁新增 Crate（由 `crates/cbx-model/tests/axioms/dag.rs` 强校验）。
2. **`unsafe` 唯一隔离区**：全仓仅 `crates/platform/cbx-platform-{win,macos,linux}` 允许 `unsafe`，每块必附 `// SAFETY:`；其余 11 个 Crate 均为 `#![forbid(unsafe_code)]`。
3. **同包兄弟能力文件零横向 `use`**：平台包内 `display.rs`、`window.rs`、`input.rs` 等兄弟文件严禁互相 `use`；共享底层 FFI 必须沉入本包 `src/ffi/`。
4. **单文件 `<= 1,500` 行硬上限**：
   > **高危预警**：`crates/platform/cbx-platform-macos/src/window.rs` 当前已有 **1,458 行**，新增 AppKit 全屏覆盖/鼠标穿透/单窗口定位 FFI 必须拆到 `cbx-platform-macos/src/ffi/` 下的新子模块，**严禁撑爆 `window.rs`**。
5. **业务层零平台分支**：`cbx-app` 与 `cbx-shell-fsm` 生产代码严禁出现 `#[cfg(target_os)]`、`#[cfg(unix|windows)]`、`.is_wayland()`、`.is_x11()`、`OsKind::` 分支；平台差异一律收口到 `PlatformCapabilities` 或 `cbx-platform-shared` Trait。
6. **瘦身依赖与零 `tokio`**：严禁引入 `xcap`、`screenshots`、`scrap`、`tokio`、`enigo`、`gtk`、`clipboard-rs`、`clipboard-win`、`arboard`。P1 标注离屏合成如需新增依赖，仅允许纯 Rust 零 `tokio` 轻量库（`tiny-skia`、`ab_glyph`）。
7. **Rust 2024 强代码规范**：
   - 生产代码禁止 `unwrap` / `expect` / `panic` / `todo` / `unimplemented` 与任何 `#[allow(clippy::*)]`；
   - 固定长度切片分块统一用 `as_chunks::<N>()`（禁用 `chunks_exact(N)`）；C 字符串统一用 `c"..."`；
   - `cbx-app` 禁止在 `crates/cbx-app/src/focus_driver.rs` 外调用 `window.focus(...)`；禁止使用 `gpui_kit::base::Root::new`（必须用 `BorderlessWindowRoot`）；
   - `cbx-app` 禁止用 `let _ = thread::spawn(...)` 丢弃线程错误（一次性任务统一走 `runtime::worker_supervisor::spawn_tracked_task`）；
   - UI 层（`history/`、`settings/`、`vault/`、`shell/`）关键写操作禁止以 `let _ =` 吞错；
   - 修改 `DaemonToWorkerMsg`（`crates/cbx-app/src/daemon/ipc.rs`）必须同步递增 `WORKER_IPC_PROTOCOL_VERSION`（当前为 `2` → `3`）；
   - 新增 UI 文案必须保证中英文 i18n 100% 键对称；
   - macOS 单元测试严禁在 `cargo test` 工作线程调用强制 AppKit 主线程的 GUI 对象（纯坐标/过滤/权限逻辑须独立拆测）；
   - 严禁提交过程性草稿目录（`docs/superpowers/`、`docs/arch-v2/`）；改平台契约或窗口角色须同提交更新 `docs/subsystems/platform-isolation.md`。
8. **提交前全绿强门禁**：
   ```bash
   cargo fmt --all -- --check
   cargo check --workspace --all-targets
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test -p cbx-model --test architecture_axioms
   cargo test --workspace
   ```

---

## 4. 功能规划（macOS 优先 · Win/Linux 顺带）

### P0：核心闭环（第一版必做，打磨到 Shottr + Snipaste 手感）

1. **毫秒级多屏冻结截图（macOS 优先）**
   - 全局快捷键触发，macOS 优先走 **ScreenCaptureKit**（macOS 14+ `SCScreenshotManager`，通过 `SCContentFilter` 自动排除当前进程 PID 窗口），低版本回退 `CGDisplayCreateImage`（RAII Guard 释放）；
   - **一屏一窗**：每个显示器独立打开 `WindowRole::ScreenshotOverlay` 无边框全屏窗口，杜绝异构 Retina 2x + 外接 1x 屏拉伸模糊；
   - 原始 top-down BGRA8888 直传 `CachedGpuImage::from_bgra_image`（跳过 PNG 编解码，< 30ms 开屏）；
   - **窗口自动吸附**：macOS 调用 `CGWindowListCopyWindowInfo` 获取可见窗口 Z-order 矩形（无需辅助功能权限）；
   - 8 控点调框、方向键 1px 微调、`Shift+方向键` 1px 改宽高、实时 `W × H` 尺寸徽章、内嵌复用 `ColorLoupe` 像素放大镜（按 `C` 复制 HEX/RGB 并退出）；
   - 快捷收口：双击 / `Enter` 复制并入剪贴板历史、`⌘S` 保存 PNG、`T` 原地贴图、`O` 选区直出 OCR（复用 `cbx-ocr`）、`Esc` 取消。
2. **「原地 1:1 纯净贴图」模式（演进现有 `PinStickerView`）**
   - 在 `crates/cbx-app/src/shell/pin_sticker.rs` 与 `crates/cbx-app/src/shell/sticker_view.rs` 扩展 `PinStickerPresentation::FramelessCapture` 形态：隐藏 18px 标题栏与多余内边距，在**截图选区原屏幕坐标 1:1 物理尺寸**浮起（仅留 1px 精致边框 + 柔和阴影，悬停浮现极简工具条）；
   - 滚轮无级缩放（放宽至 `20%–500%`）、`⌘/Ctrl+滚轮` 调透明度（`20%–100%`）、90° 旋转（`R`）、水平/垂直翻转（`H`/`V`）、1:1 重置（`⌘0`）、右键另存为 PNG / 复制 / OCR / 关闭全部贴图、双击关闭；
   - **差异化闭环**：统一全局贴图快捷键（如 `⌥T` / `F3`）——剪贴板是图片时以 `FramelessCapture` 纯净形态贴出，是文本/代码/色卡时以现有 `Card` 形态贴出；
   - **双进程保活**：扩展 `crates/cbx-app/src/shell/effect_executor.rs` 休眠判定，只要存在活动截图遮罩或存活贴图，`ephemeral_ui_worker` 严禁在 20s 后深休眠退出。

### P1：高频生产力（拉开体验差距）

3. **Ksnip 式解耦矢量标注引擎**
   - 纯数据模型放 `cbx-model`，状态机放 `cbx-shell-fsm`，离屏合成算法放 `cbx-platform-shared`（与截图遮罩、贴图二次编辑彻底解耦）；
   - 7 个核心矢量工具：**矩形、椭圆、箭头、自由画笔/荧光高亮、马赛克/模糊（护隐私刚需）、文字、序号气泡 ①②③**；
   - **Shottr 聚光灯（Spotlight）**：选区内框出重点区域，周围自动压暗；
   - Flameshot 式交互：滚轮直接调整画笔粗细/字号、点击已有标注拖动修改/删除、无限 `⌘Z / ⌘⇧Z` 撤销重做；
   - **离屏物理分辨率合成**：严禁反截 GPUI 窗口！导出必须在后台线程用纯 Rust `tiny-skia` + `ab_glyph` 将「原始物理裁剪图 + 矢量标注队列」精确光栅化。
4. **贴图进阶**
   - **鼠标穿透（Ghost Mode）**：半透明 + macOS `[NSWindow setIgnoresMouseEvents:YES]`，前端/客户端像素级对照设计稿刚需，系统托盘/快捷键一键解除穿透；
   - **贴图二次标注**：在贴图上按 `Space` 直接复用同一套标注引擎继续编辑，改完按 `Enter` 重新合成并更新/复制；
   - **一键隐藏/恢复全部贴图**（临时清桌面不销毁）。

### P2：Win/Linux 顺带补齐 + 远期彩蛋

5. **Windows 顺带补齐**：复用 `crates/platform/cbx-platform-win/src/display.rs` 现有 RAII Guard 实现逐屏 GDI `BitBlt(..., SRCCOPY | CAPTUREBLT)`；`EnumWindows` + `DwmGetWindowAttribute(DWMWA_EXTENDED_FRAME_BOUNDS)` 枚举窗口；`WS_EX_TRANSPARENT` 切换鼠标穿透。
6. **Linux 顺带补齐**：X11 复用 `dlopen` 扩展 `XShmGetImage`（不可用回退 `XGetImage`）+ `_NET_CLIENT_LIST_STACKING`；Wayland 复用现有无 `tokio` 的 `zbus` 调用 `org.freedesktop.portal.Screenshot`，在 `PlatformCapabilities::screen_capture_state()` 中诚实标注 `Degraded { reason: RequiresPortalPermission }`，拿图后进入标注/贴图/入库流程（绝不走 XWayland `XGetImage`）。
7. **远期可选彩蛋**：像素标尺（测量两元素像素间距）、剪贴板历史图片右键「编辑标注 / 贴图」、记住上次选区、圆角渐变背景美化套壳。

### 明确不做的非目标（避免项目变形）

- ❌ 录屏 / GIF 录制（复杂度高、偏离剪贴板定位）
- ❌ 滚动长截图（macOS 跨应用滚动拼接极易踩坑，远期再评估）
- ❌ 在线图床 / 云端上传（违背 ClipboardX 纯离线零遥测原则）

---

## 5. 14-Crate 详细落位与接口契约设计

### 5.1 Crate 落位映射表

> 注：未创建的新规划文件省略 `crates/` 前缀以兼容 `crates/cbx-model/tests/axioms/docs_sync.rs` 路径校验；已有文件保留完整 `crates/...` 路径。

| Crate | 修改的已有文件 | 规划新增文件（尚未创建） | 核心职责 |
| :--- | :--- | :--- | :--- |
| `cbx-model` | `crates/cbx-model/src/window_roles.rs`、`crates/cbx-model/src/capabilities.rs`、`crates/cbx-model/src/shortcuts.rs`、`crates/cbx-model/src/settings.rs` | `cbx-model/src/screenshot.rs` | `WindowRole::ScreenshotOverlay`、`screen_capture_state()`、`CapturedDisplayFrame`、`ScreenWindowRect`、`SelectionRect`、`ResizeHandle`、`AnnotationItem`、`ScreenshotAction`、全局截图/贴图快捷键配置 |
| `cbx-platform-shared` | `crates/platform/cbx-platform-shared/src/display.rs`、`crates/platform/cbx-platform-shared/src/window_frame.rs`、`crates/platform/cbx-platform-shared/src/input/mod.rs` | `cbx-platform-shared/src/screenshot_ops.rs` | 扩展 `DisplayBackend` 与 `WindowFrameBackend`（带诚实默认实现）；扩展 `GlobalHotkeySlots`；跨端纯算法（裁剪、窗口吸附命中、像素马赛克/模糊、PNG 编码、`tiny-skia` 标注合成） |
| `cbx-platform-macos` | `crates/platform/cbx-platform-macos/src/display.rs`、`crates/platform/cbx-platform-macos/src/window.rs`（严格控制 ≤ 1,500 行） | `cbx-platform-macos/src/ffi/screen_capture.rs`、`cbx-platform-macos/src/ffi/overlay_window.rs` | `ScreenCaptureKit`（回退 `CGDisplayCreateImage`）抓帧、`CGWindowListCopyWindowInfo` 窗口枚举、`CGPreflightScreenCaptureAccess` 权限探针、`NSPanel` 全屏覆盖与 `setIgnoresMouseEvents` |
| `cbx-platform-win` | `crates/platform/cbx-platform-win/src/display.rs`、`crates/platform/cbx-platform-win/src/window.rs` | — | GDI `BitBlt` 整屏抓帧、`EnumWindows` + DWM 窗口框、`WS_EX_TOPMOST`/`WS_EX_TRANSPARENT` |
| `cbx-platform-linux` | `crates/platform/cbx-platform-linux/src/common/display.rs` | `cbx-platform-linux/src/ffi/portal_screenshot.rs` | X11 `XShmGetImage`/`XGetImage` + `_NET_CLIENT_LIST_STACKING`；Wayland `zbus` Portal Screenshot |
| `cbx-shell-fsm` | `crates/cbx-shell-fsm/src/lib.rs` | `cbx-shell-fsm/src/screenshot_fsm.rs`、`cbx-shell-fsm/src/annotation_fsm.rs` | 纯函数 `ScreenshotFsm` 与 `AnnotationFsm` + `proptest` 属性测试 |
| `cbx-app` | `crates/cbx-app/src/daemon/ipc.rs`、`crates/cbx-app/src/shell/pin_sticker.rs`、`crates/cbx-app/src/shell/sticker_view.rs`、`crates/cbx-app/src/shell/popup_coordinator.rs`、`crates/cbx-app/src/shell/effect_executor.rs`、`crates/cbx-app/src/settings/hotkeys.rs`、`crates/cbx-app/src/settings/window_sticker.rs`、`crates/cbx-app/src/i18n.rs` | `cbx-app/src/shell/screenshot/` | `DaemonToWorkerMsg` 扩展与协议版本递增（`2 -> 3`）、一屏一窗截图遮罩 UI、4-Quad 遮罩 + 矢量画布、复用 `ColorLoupe` 与 `cbx-ocr`、纯净 1:1 贴图与右键菜单、设置页与双语 i18n |

### 5.2 核心 Trait 扩展签名草案

`DisplayBackend`（新增带诚实默认实现的方法，不破坏 `NoopDisplayBackend` 与未实现后端）：

```rust
fn screen_recording_permission_granted(&self) -> bool { true }
fn request_screen_recording_permission(&self) -> bool { false }
fn capture_all_displays(&self, exclude_own_windows: bool) -> Vec<CapturedDisplayFrame> {
    let _ = exclude_own_windows;
    Vec::new()
}
fn visible_window_rects(&self, exclude_own_windows: bool) -> Vec<ScreenWindowRect> {
    let _ = exclude_own_windows;
    Vec::new()
}
```

`WindowFrameBackend`（新增带诚实默认实现的方法）：

```rust
fn configure_screenshot_overlay_window(&self, _handle: NativeWindowHandle, _phys_bounds: ScreenRect) {}
fn set_window_click_through(&self, _handle: NativeWindowHandle, _enabled: bool) -> bool { false }
fn move_window_visual_to(&self, _handle: NativeWindowHandle, _phys_x: i32, _phys_y: i32) -> bool { false }
fn set_window_visible(&self, _handle: NativeWindowHandle, _visible: bool) -> bool { false }
```

### 5.3 纯函数状态机流转（`ScreenshotFsm`）

```text
Idle
 └── StartSession(displays, windows) ──> HoverSnap (鼠标移动按 Z-order 吸附顶层窗口)
                                           ├── LeftDown + Drag ──> DraggingNew (自动归一化负向拖拽)
                                           ├── LeftClick (hit window) ──> Selected (选中整窗)
                                           └── Esc ──> Idle (关闭全部遮罩并释放纹理)

DraggingNew
 └── LeftUp ──> Selected (宽/高 < 阈值回退 HoverSnap)

Selected
 ├── Drag interior ──> 平移选区（钳制在显示器边界内）
 ├── Drag 8 handles ──> 缩放选区（Shift 锁定等比，自动归一化）
 ├── Arrow / Shift+Arrow ──> 1px 平移 / 1px 改宽高（永不越界）
 ├── Enter / DoubleClick / Action(Copy|Pin|Ocr|Save) ──> Committing -> Idle
 ├── EnterAnnotate ──> Annotating (P1 阶段接入 AnnotationFsm，Undo/Redo)
 └── Esc ──> 回退 HoverSnap 或直接退出 Idle
```

### 5.4 落地前必避的 4 个实战坑点

1. **异构多屏 DPI 必须「一屏一窗」**：禁止创建一个覆盖所有显示器的巨型跨屏窗口；否则 macOS Retina 2x + 外接 1x 屏或 Windows 150% + 100% 下会出现位图拉伸模糊、坐标偏移及无法跨 Space 覆盖。
2. **双进程热分离的保活边界**：macOS/Linux 开启了 `prefer_ephemeral_ui_worker`（隐藏 20s 退出 UI 进程）。必须保证存在任意存活的 `PinSticker` **或** 活动 `ScreenshotOverlay` 时阻止深休眠退出。
3. **macOS 15+ 录屏权限与自排除**：`CGWindowListCreateImage` 已废弃，优先走 `ScreenCaptureKit`（`SCScreenshotManager`）并排除自身 PID，配合 `CGPreflightScreenCaptureAccess()` 接入 `CapabilityState` 三态引导，绝不静默失败。
4. **Wayland 诚实降级**：Wayland 禁止客户端指定顶层窗口绝对坐标（`absolute_screen_coords = false`），因此「原地 1:1 坐标贴回」在纯 Wayland 下诚实交给合成器放置，且绝不走 XWayland `XGetImage`（会抓出全黑帧）。

---

## 6. 分阶段外部 Agent 提示词包（Prompts）

> **使用方法**：每个阶段建议开**独立会话**执行，每次都先完整粘贴 **【公共前置约束】**，再粘贴对应阶段的 **【阶段 Prompt】**。上一阶段门禁全绿并核验 `git diff` 后，再进入下一阶段。

---

### 【公共前置约束】（每个阶段必带）

```text
你正在为 Rust 2024 + GPUI 桌面应用 ClipboardX 开发截图与贴图功能（macOS 优先，Win/Linux 顺带）。
动手前请先阅读仓库根目录的 AGENTS.md、LESSONS.md 与 docs/subsystems/platform-isolation.md。

你必须严格遵守以下不可违背的仓库红线：
1. 工作区必须保持精确 14 个 Crate，禁止新增 Crate。
2. 全仓仅 `crates/platform/cbx-platform-{win,macos,linux}` 允许 `unsafe`（每块必附 `// SAFETY:`）；其余 11 个 Crate 均为 `#![forbid(unsafe_code)]`。
3. 平台包内兄弟能力文件（如 `display.rs` 与 `window.rs`）严禁互相 `use`，共享底层 FFI 必须放进本包 `src/ffi/`。
4. 任意单文件不得超过 1,500 行（注意 `cbx-platform-macos/src/window.rs` 已达 1,458 行，新 FFI 必须拆入 `src/ffi/`）。
5. `cbx-app` 与 `cbx-shell-fsm` 严禁出现 `#[cfg(target_os)]`、`#[cfg(unix|windows)]`、`.is_wayland()`、`.is_x11()`、`OsKind::` 分支，平台差异统一走 `PlatformCapabilities` 或 `cbx-platform-shared` Trait。
6. 严禁引入 `xcap`、`screenshots`、`scrap`、`tokio`、`enigo`、`gtk`、`clipboard-rs`、`clipboard-win`、`arboard`。
7. 生产代码严禁 `unwrap`/`expect`/`panic`/`todo`/`unimplemented` 与任何 `#[allow(clippy::*)]`；定长切片分块用 `as_chunks::<N>()`，C 字符串用 `c"..."`；`cbx-app` 仅允许在 `focus_driver.rs` 调 `window.focus(...)`；窗口根部必须使用 `BorderlessWindowRoot`；UI 关键写操作与线程创建严禁 `let _ =` 吞错；新增文案必须保证中英文 i18n 100% 键对称。
8. 不要在仓库内提交临时设计草稿（如 `docs/superpowers/`、`docs/arch-v2/`）。若修改了平台 Trait 或窗口角色，须同提交更新 `docs/subsystems/platform-isolation.md`。
9. 未经用户明确要求，不要执行 git commit / push。完成后必须运行并确保全部通过：
   - `cargo fmt --all -- --check`
   - `cargo check --workspace --all-targets`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test -p cbx-model --test architecture_axioms`
   - `cargo test --workspace`
```

---

### 【阶段 1 Prompt】领域模型、平台契约与纯函数截图状态机（零 UI、零 unsafe）

```text
请完成截图与贴图功能的「阶段 1：领域模型、跨端契约与纯函数状态机」，仅修改以下纯安全 Crate：
`cbx-model`、`cbx-platform-shared`、`cbx-shell-fsm`（以及为保证编译通过所需的三端/门面最小适配，不写原生抓屏实现）。

具体任务：
1. `cbx-model`：
   - 在 `window_roles.rs` 新增 `WindowRole::ScreenshotOverlay`（同步更新单测）。
   - 在 `capabilities.rs` 新增录屏权限与截屏能力字段及三态方法 `screen_capture_state(&self) -> CapabilityState`（新增 `CapabilityBlockReason::MissingScreenRecordingPermission` 及对应中英文 locale key）。
   - 在 `settings.rs` 新增便携配置项：`screenshot_hotkey: String`、`pin_clipboard_hotkey: String`、`screenshot_auto_pin_frameless: bool`、`screenshot_save_dir: Option<String>`。
   - 新增 `cbx-model/src/screenshot.rs` 定义纯领域类型：`CapturedDisplayFrame`（含 `display_id`、物理 `bounds: ScreenRect`、逻辑尺寸、`scale_factor: f32`、`width_px`/`height_px`、`bgra_bytes: Vec<u8>`）、`ScreenWindowRect`（物理矩形 + `z_order` + 非敏感标识）、`ScreenshotAction`（`Copy` / `Pin` / `Ocr` / `Save` / `Cancel`）、`SelectionRect`、`ResizeHandle`（8 控点）。
   - 在 `HotkeyEventKind` 增加 `ScreenshotPressed`、`PinClipboardPressed`、`ToggleAllStickersHiddenPressed`。
2. `cbx-platform-shared`：
   - 扩展 `DisplayBackend`（带诚实默认实现，不破坏 `NoopDisplayBackend`）：
     - `fn screen_recording_permission_granted(&self) -> bool { true }`
     - `fn request_screen_recording_permission(&self) -> bool { false }`
     - `fn capture_all_displays(&self, exclude_own_windows: bool) -> Vec<CapturedDisplayFrame> { Vec::new() }`
     - `fn visible_window_rects(&self, exclude_own_windows: bool) -> Vec<ScreenWindowRect> { Vec::new() }`
   - 扩展 `WindowFrameBackend`（带诚实默认实现）：
     - `fn configure_screenshot_overlay_window(&self, _handle: NativeWindowHandle, _phys_bounds: ScreenRect) {}`
     - `fn set_window_click_through(&self, _handle: NativeWindowHandle, _enabled: bool) -> bool { false }`
     - `fn move_window_visual_to(&self, _handle: NativeWindowHandle, _phys_x: i32, _phys_y: i32) -> bool { false }`
     - `fn set_window_visible(&self, _handle: NativeWindowHandle, _visible: bool) -> bool { false }`
   - 扩展 `input/mod.rs` 的 `GlobalHotkeySlots`，纳入 `screenshot`、`pin_clipboard`、`toggle_stickers_hidden`。
   - 新增 `cbx-platform-shared/src/screenshot_ops.rs`：纯 Rust 算法实现
     - `crop_bgra_region(frame, local_phys_rect) -> Option<(u32, u32, Vec<u8>)>`（严格防溢出、零 `chunks_exact`）；
     - `hit_test_snap_window(windows, cursor_phys, display_bounds) -> Option<ScreenRect>`（按 Z-order 优先最顶层可见窗口并裁剪到显示器边界）；
     - `encode_bgra_to_png_bytes(w, h, bgra) -> Result<Vec<u8>, ...>`（复用现有 `image` crate）。
3. `cbx-shell-fsm`：
   - 新增 `cbx-shell-fsm/src/screenshot_fsm.rs` 实现纯函数 `ScreenshotFsm`：
     - 状态：`Idle` -> `HoverSnap`（鼠标移动吸附窗口）-> `DraggingNew`（拖拽新建选区）-> `Selected`（整体平移、8 控点缩放、Shift 锁定正方形、方向键 1px 微调、Shift+方向键 1px 改宽高、双击确认、Esc 取消/回退）。
   - 编写单元测试 + `proptest` 属性测试，验证：选区永不越出显示器边界、从右下往左上拖拽正确归一化、1px 微调不越界、裁剪函数对任意合法/非法输入永不 panic。

交付要求：
- 仅做上述纯安全层与测试，先不写 macOS FFI 和 GPUI 视图。
- 跑通全部门禁命令并汇报变更文件清单与测试结果。
```

---

### 【阶段 2 Prompt】macOS 原生抓屏（ScreenCaptureKit）、窗口吸附、全屏覆盖与鼠标穿透

```text
请完成「阶段 2：macOS 原生截图与贴图平台后端」，主要修改 `cbx-platform-macos`、`cbx-platform`（能力装配）及 `docs/subsystems/platform-isolation.md`。

架构约束提醒：
- `cbx-platform-macos/src/window.rs` 当前已达 1,458 行，绝对禁止超过 1,500 行！所有新增的 Objective-C / CoreGraphics / ScreenCaptureKit FFI 必须拆到 `cbx-platform-macos/src/ffi/` 下的独立模块（如 `ffi/screen_capture.rs` 与 `ffi/overlay_window.rs`）。
- `display.rs` 与 `window.rs` 严禁互相 `use`。
- macOS 单元测试不得在 `cargo test` 工作线程中调用强制主线程的 AppKit GUI 对象；把坐标换算、窗口过滤规则、权限判定拆为纯函数做单元测试。

具体任务：
1. **权限探针与能力上报**：
   - 在 `cbx-platform-macos/src/ffi/screen_capture.rs` 封装 `CGPreflightScreenCaptureAccess()` 与 `CGRequestScreenCaptureAccess()`；
   - 在 `MacosDisplayBackend` 实现 `screen_recording_permission_granted` / `request_screen_recording_permission`，并在 `cbx-platform` 探测 macOS `PlatformCapabilities` 时正确填充录屏权限状态。
2. **多屏静态冻结抓帧（`capture_all_displays`）**：
   - 复用 `appkit::snapshot_display_space()` 获取所有活跃显示器的精确物理像素尺寸、逻辑 `frame` 与 `backingScaleFactor`（确保 Retina 2x 与外接 1x 异构多屏不偏移）。
   - 优先通过动态加载/绑定 `ScreenCaptureKit`（macOS 14+ `SCScreenshotManager`，通过 `SCContentFilter` 排除当前进程 `PID` 的窗口，避免把自己主面板/小胶囊截进去），输出紧致 top-down `BGRA8888` 缓冲；在 macOS 13 或 `SCScreenshotManager` 不可用时安全回退至 `CGDisplayCreateImage`（配合 `CGImageGuard` / `CGBitmapContextGuard` RAII 释放，杜绝内存泄漏）。
3. **可见窗口矩形枚举（`visible_window_rects`）**：
   - 使用 `CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID)`；
   - 过滤 `kCGWindowLayer != 0`（排除菜单栏/Dock/覆盖层）、透明或宽高 < 16pt 的幽灵窗口；当 `exclude_own_windows == true` 时排除当前进程 PID；
   - 通过 `CocoaMultiDisplaySpace` 转换为与 `CapturedDisplayFrame` 一致的物理坐标 `ScreenRect`，保留从顶到底的 Z-order。
4. **全屏覆盖窗与贴图原生能力（`window.rs` + `ffi/overlay_window.rs`）**：
   - `configure_screenshot_overlay_window`：将给定 `NativeWindowHandle` 对应的 `NSWindow`/`NSPanel` 设为无边框、透明底、禁用阴影、窗口层级高于菜单栏与 Dock（如 `NSScreenSaverWindowLevel` 或 `CGShieldingWindowLevel`）、设置 `NSWindowCollectionBehaviorCanJoinAllSpaces | FullScreenAuxiliary | Stationary`，精确摆放至对应显示器的 Cocoa frame（零动画弹出）。
   - `set_window_click_through`：调用 `[nsWindow setIgnoresMouseEvents:enabled]` 实现贴图鼠标穿透。
   - `move_window_visual_to` & `set_window_visible`：支持按 `NativeWindowHandle` 精确移动单个贴图到物理坐标（用于原地 1:1 贴图）及一键隐藏/恢复。
5. 同步更新 `docs/subsystems/platform-isolation.md` 单点排障表与契约说明。

交付要求：
- 所有 `unsafe` 必须附准确 `// SAFETY:` 注释且使用 RAII Guard 管理 CoreFoundation/CoreGraphics 句柄。
- 跑通全部门禁命令（含 `architecture_axioms`）。
```

---

### 【阶段 3 Prompt】GPUI 一屏一窗截图交互、放大镜取色、选区 OCR 与双进程热键打通

```text
请完成「阶段 3：GPUI 全屏冻结截图 UI、选区 OCR 与双进程热键闭环」，主要修改 `cbx-app`。

架构约束提醒：
- `cbx-app` 零 `target_os` / `OsKind::` 分支；通过 `PlatformCapabilities::screen_capture_state()` 门控。
- 不要在 `focus_driver.rs` 外调 `window.focus(...)`；窗口根部必须使用 `BorderlessWindowRoot`。
- 后台 PNG 编码与 OCR 调度必须走 `runtime::worker_supervisor::spawn_tracked_task`，严禁 `let _ = thread::spawn(...)`。
- 修改 `DaemonToWorkerMsg` 必须递增 `WORKER_IPC_PROTOCOL_VERSION`（当前 `2` -> `3`）。

具体任务：
1. **双进程热键与 IPC 打通**：
   - 在 `crates/cbx-app/src/daemon/ipc.rs` 扩展 `DaemonToWorkerMsg`：`StartScreenshot`、`PinLatestClipboard`、`ToggleAllStickersHidden`，递增 `WORKER_IPC_PROTOCOL_VERSION`；
   - 在 `crates/cbx-app/src/daemon/` 的热键分发与托盘菜单中接入「截图」入口（触发后如 UI worker 未启动则自动拉起并发送消息）；
   - 在 `crates/cbx-app/src/shell/effect_executor.rs` 的休眠保活判定中新增 `has_screenshot_overlays: !shell.screenshot_overlays.is_empty()`，确保截图期间与贴图存活期间 UI worker 永不深休眠退出。
2. **一屏一窗截图遮罩层（`cbx-app/src/shell/screenshot/`）**：
   - 启动截图前检查 `screen_capture_state()`：若缺少权限（如 macOS 录屏权限未授），弹出清晰的原生引导/提示并触发权限申请，绝不静默无反应。
   - 调用 `capture_all_displays(true)` 与 `visible_window_rects(true)`；为每个 `CapturedDisplayFrame` 打开一个独立 `WindowRole::ScreenshotOverlay` 窗口，背景直接通过 `CachedGpuImage::from_bgra_image` 零编码渲染冻结帧。
   - 使用 GPUI `canvas` 渲染：
     - **4-Quad 暗色遮罩**（围绕选区上下左右 4 个矩形，零锯齿高帧率）；
     - 选区 1px 高亮边框 + 8 个拖拽控点 + 顶部尺寸徽章（`W × H`）；
     - 光标附近内嵌像素放大镜（对齐 `color_loupe.rs` 样式，实时显示坐标与中心点 HEX/RGB，按 `C` 键复制色值并退出截图）；
     - 选区下方（近底边自动翻至上方）浮现极简工具条：**复制 (`Enter`)、贴图 (`T`)、OCR (`O`)、保存 (`⌘S`)、取消 (`Esc`)**。
   - 所有交互事件全部驱动阶段 1 的 `ScreenshotFsm`；任意窗口确认或按 `Esc` 时，统一关闭全部屏幕的遮罩窗口并调用 `release_gpu_image` 释放所有冻结帧纹理。
3. **动作收口**：
   - **复制**：裁剪 BGRA -> 后台编码 PNG -> 写入系统剪贴板并触发 ClipboardX 历史入库；
   - **选区 OCR**：裁剪 BGRA -> PNG -> 调用现有 `cbx-ocr` 管线识别 -> 将识别文本写入剪贴板并弹反馈；
   - **保存**：弹出原生文件保存对话框或保存到配置的默认目录；
   - **贴图**：触发阶段 4 接口，传入选区的原始物理屏幕位置 `ScreenRect`、逻辑尺寸与裁剪后的 `CachedGpuImage` / PNG 字节。
4. **设置页与 i18n**：
   - 在 `crates/cbx-app/src/settings/hotkeys.rs` 与 `crates/cbx-app/src/settings/window_sticker.rs` 加入截图热键、贴图热键与录屏权限状态卡片；
   - 补全 `crates/cbx-app/src/i18n.rs` 中英文 100% 对称键值。

交付要求：
- 编写 headless UI 测试覆盖：启动截图 -> 窗口吸附 -> 选区微调 -> `Esc` 取消纹理全释放 / `Enter` 复制闭环。
- 跑通全部门禁命令。
```

---

### 【阶段 4 Prompt】原地 1:1 纯净贴图升级（Shottr/Snipaste 手感 + 鼠标穿透）

```text
请完成「阶段 4：原地 1:1 纯净贴图与贴图进阶交互」，基于现有的 `crates/cbx-app/src/shell/pin_sticker.rs`、`crates/cbx-app/src/shell/sticker_view.rs` 与 `crates/cbx-app/src/shell/popup_coordinator.rs` 演进（不另起第二套贴图窗口系统）。

具体任务：
1. **双呈现形态**：
   - 保留现有 `Card` 形态用于剪贴板文本/代码/文件/色卡贴纸；
   - 新增 `FramelessCapture` 纯净形态用于截图贴图及全局贴图快捷键贴出的纯图片：
     - 去掉顶部 18px 标题栏与多余内边距，让图片主体 1:1 铺满卡片区域，仅保留 1px 精致半透明边框 + 柔和阴影；
     - 截图点「贴图」后，使用 `move_window_visual_to` 将贴图窗口精确锚定在**截图选区的原屏幕物理坐标**上，尺寸 1:1 吻合选区逻辑宽高，做到“从屏幕原地撕下来”的无感过渡。
2. **专业贴图交互补齐**：
   - 缩放范围扩至 `0.20..=5.00`（滚轮平滑缩放），`⌘/Ctrl+滚轮` 调透明度（`0.20..=1.00`）；
   - 增加图像变换：顺时针旋转 90°（快捷键 `R`）、水平翻转（`H`）、垂直翻转（`V`）、1:1 重置（`⌘0`）；
   - 右键菜单（复用现有 `ContextPopup` 样式）：复制图片、OCR 识字、另存为 PNG、旋转 90°、开启鼠标穿透、重置 1:1、关闭此贴图、关闭全部贴图；
   - **鼠标穿透（Ghost Mode）**：调用 `WindowFrameBackend::set_window_click_through(handle, true)`，开启时自动将透明度降至默认参考值（如 60%），并在系统托盘菜单提供「解除全部贴图穿透」与「隐藏/显示全部贴图」开关。
3. **全局贴图热键联动（ClipboardX 差异化闭环）**：
   - 按下 `PinClipboardPressed`（如 `⌥T` / `F3`）时：读取最近一条剪贴板记录——若是图片则以 `FramelessCapture` 形态贴出，若是代码/文本/色卡则以现有 `Card` 形态贴出。

交付要求：
- 确保关闭/隐藏贴图时彻底调用 `release_gpu_image` 与 `unbind_window_role`，零 GPU 纹理与窗口句柄泄漏。
- 补全单测与中英文 i18n，跑通全部门禁命令。
```

---

### 【阶段 5 Prompt / P1】Ksnip 式解耦矢量标注引擎 + Spotlight 聚光灯 + 贴图二次标注

```text
请完成「阶段 5（P1）：解耦矢量标注引擎、离屏物理分辨率合成与贴图二次标注」。

设计原则：
- 借鉴 Ksnip，标注状态与渲染引擎必须完全独立于「截图遮罩」和「贴图窗口」，使截图期间、贴图二次标注（按 `Space`）共用同一套代码。
- 绝对禁止通过“反截 GPUI 窗口”来保存标注结果！导出必须把「原始物理分辨率裁剪图 + 矢量标注队列」在后台线程光栅化合成。

具体任务：
1. **依赖引入（保持极度瘦身）**：
   - 在根 `Cargo.toml` 引入纯 Rust 轻量 2D 光栅化库 `tiny-skia`（零 C/C++、零 `tokio`）及轻量字体光栅库 `ab_glyph`（用于文字标注与序号气泡数字）。
2. **标注数据模型（`cbx-model/src/screenshot.rs`）与状态机（`cbx-shell-fsm/src/annotation_fsm.rs`）**：
   - 定义 8 种矢量图元 `AnnotationItem`：
     1. `Rect`（描边/实心、可选圆角）
     2. `Ellipse`
     3. `Arrow`（带等比三角形箭头尖端）
     4. `Freehand`（平滑折线，支持普通画笔与半透明荧光笔模式）
     5. `Mosaic` / `Blur`（矩形区域像素化/盒式模糊，用于隐私打码）
     6. `Text`（位置、内容、字号、颜色、描边/底色）
     7. `CounterBubble`（自动递增序号 ① ② ③）
     8. `Spotlight`（Shottr 聚光灯：记录重点亮区矩形，合成时暗化选区其余部分）
   - 支持全量 Undo / Redo 栈、选中已有标注拖动平移/删除、滚轮直接调整当前工具线宽/字号（Flameshot 手感）。
3. **离屏高保真合成器（`cbx-platform-shared/src/screenshot_ops.rs`）**：
   - 实现 `composite_annotations_onto_bgra(base_w, base_h, base_bgra, scale_factor, items) -> Vec<u8>`：
     - 先处理 `Spotlight`（暗化非亮区）与 `Mosaic/Blur`（直接在像素缓冲做块状像素化，确保原敏感像素彻底不可逆销毁）；
     - 再用 `tiny-skia` 按 `scale_factor` 绘制抗锯齿矢量图形与文字/序号气泡。
   - 写单元测试 + `proptest` 验证：打码后原像素不可恢复、空列表原样返回、越界标注自动安全裁剪不 panic。
4. **UI 接入（`cbx-app`）**：
   - 在截图选区悬浮工具条接入 8 个标注工具 + 颜色/粗细快捷条；实时用 GPUI `canvas` 预览矢量标注；
   - 在 `PinStickerView`（`FramelessCapture` 模式）支持按 `Space` 或点工具条进入「二次标注模式」，改完按 `Enter` 重新合成并更新贴图/复制。

交付要求：
- 跑通全部门禁命令（含 `architecture_axioms`，确保 `Cargo.lock` 零 `tokio` 且单文件均 <= 1,500 行）。
```

---

### 【阶段 6 Prompt / P2】Windows 与 Linux 顺带补齐

```text
请完成「阶段 6：Windows 与 Linux 平台捕获与穿透顺带补齐」，确保三端 CI 均能编译、测试与诚实运行。

具体任务：
1. **Windows (`cbx-platform-win`)**：
   - 复用 `crates/platform/cbx-platform-win/src/display.rs` 现有 RAII Guard（`ScreenDcGuard`、`MemoryDcGuard`、`DibSectionGuard`）实现 `capture_all_displays`（逐显示器 GDI `BitBlt(..., SRCCOPY | CAPTUREBLT)`，兼容负坐标副屏与混合 DPI）；
   - 实现 `visible_window_rects`（`EnumWindows` + `IsWindowVisible` + 跳过最小化/幽灵窗 + `DwmGetWindowAttribute(DWMWA_EXTENDED_FRAME_BOUNDS)`，排除本进程 PID）；
   - 在 `crates/platform/cbx-platform-win/src/window.rs` 实现 `configure_screenshot_overlay_window`（`WS_EX_TOPMOST | WS_EX_TOOLWINDOW` 精确覆屏）与 `set_window_click_through`（切换 `WS_EX_TRANSPARENT`）。
2. **Linux (`cbx-platform-linux`)**：
   - X11：在 `ffi/` 扩展 `dlopen` 支持 `XShmGetImage`（不可用回退 `XGetImage`）实现 `capture_all_displays`，读取 `_NET_CLIENT_LIST_STACKING` 实现 `visible_window_rects`；
   - Wayland：复用现有 `zbus`（零 `tokio`、零外部 CLI）在 `cbx-platform-linux/src/ffi/portal_screenshot.rs` 调用 `org.freedesktop.portal.Screenshot`，在纯 Wayland 下诚实通过 `PlatformCapabilities::screen_capture_state()` 标记为 `Degraded { reason: RequiresPortalPermission }`，拿回截图后直接进入标注/贴图/入库流程；
   - 严禁在 Wayland 下走 XWayland `XGetImage`。
3. 同步更新 `docs/subsystems/platform-isolation.md`，在三端交叉检查条件编译分支无警告，并跑通全部门禁命令。
```

---

## 7. 外部 Agent 分阶段协作与验收清单

1. **按阶段隔离会话**：严格按 `阶段 1 → 2 → 3 → 4 → 5 → 6` 顺序推进，每阶段单开干净会话，每次携带 **【公共前置约束】+ 对应阶段 Prompt**。
2. **最快可用里程碑**：完成 **阶段 1 ~ 阶段 4** 后，macOS 端即可完整体验「毫秒级冻结截图 + 窗口吸附 + 放大镜取色 + 选区 OCR + 原地 1:1 纯净贴图 + 鼠标穿透」。
3. **每阶段必检 3 项**：
   - `cargo test -p cbx-model --test architecture_axioms` 全绿（自动拦截 `target_os` 泄漏、超 1,500 行文件、`tokio`、漏译 i18n、吞错、新增 Crate）；
   - 人工快速审查真实 `git diff`（重点核查 macOS `CoreGraphics`/`ScreenCaptureKit` 句柄是否全部 RAII 释放、`window.rs` 未超限、无硬编码敏感日志）；
   - 涉及 `DaemonToWorkerMsg` 变更确认 `WORKER_IPC_PROTOCOL_VERSION` 已递增。
4. **macOS 实机重点验收场景**：
   - Retina 2x 内屏 + 外接 1x 副屏异构双屏分别截图与跨屏切换，无拉伸偏移；
   - 未授屏幕录制权限时点击截图，有清晰原生引导且不崩溃/不静默；
   - 截图按 `T` 贴图后原地 1:1 无闪烁浮起，等待 > 25 秒确认 `ephemeral_ui_worker` 未误退出；
   - 开启鼠标穿透后点击穿透到底层应用，托盘菜单可一键恢复交互。
