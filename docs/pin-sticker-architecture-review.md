# 截图贴图与剪贴板贴图：架构关系与收口建议

> 本文沉淀对 ClipboardX 中“截图内贴图”与“原版剪贴板贴图”的代码关系梳理、合理性评估及后续轻量收口建议。所有路径与符号均对照当前源码核实。

---

## 1. 结论总览

- **不是两个独立功能，代码也并非各自独立**。两者底层共用同一套桌面贴图引擎 [`PinStickerView`](../crates/cbx-app/src/shell/pin_sticker.rs)、同一个窗口角色 `WindowRole::PinSticker` 以及同一个窗口生命周期池 `ShellController.pin_stickers`。
- **唯一的分叉只在“打开贴图窗口的入口”**（数据来源与初始定位策略不同）。截图贴图在后台完成历史落盘并回绑真实 `ClipItemId` 之后，与从剪贴板历史贴出来的图片贴图完全等价。
- **整体设计合理，不建议大改**：既不应拆分成两套贴图系统，也不应取消截图的“零延迟内存开窗”通道。仅建议针对 3 处实现细节做轻量收口。

---

## 2. 共享核心与架构链路

### 2.1 完全复用的贴图模块

| 模块路径 | 核心符号 | 共享职责 |
| :--- | :--- | :--- |
| [crates/cbx-app/src/shell/pin_sticker.rs](../crates/cbx-app/src/shell/pin_sticker.rs) | `PinStickerView`、`PinStickerPayload`、`PinStickerMode` | 统一贴图状态、缩放/透明度步进、几何尺寸计算、模式切换（`FramelessCapture` 无边框 1:1 贴图 / `Card` 带标题栏与底栏的卡片） |
| [crates/cbx-app/src/shell/sticker_view.rs](../crates/cbx-app/src/shell/sticker_view.rs) | `Render for PinStickerView` | 无边框图片、卡片图片、便签文本/代码、色卡统一渲染、工具条、右键菜单与标注输入叠加层 |
| [crates/cbx-app/src/shell/sticker_image.rs](../crates/cbx-app/src/shell/sticker_image.rs) | `release_gpu_resources_for_hide`、`load_source_png_bytes`、`load_source_bgra` | 缩放/旋转/翻转/二次标注、按需加载源图与 GPU 纹理显式生命周期管理 |
| [crates/cbx-app/src/shell/sticker_menu.rs](../crates/cbx-app/src/shell/sticker_menu.rs) | 右键上下文菜单 | 模式切换（无边框 / 卡片）、常用操作入口 |
| [crates/cbx-app/src/shell/sticker_ocr.rs](../crates/cbx-app/src/shell/sticker_ocr.rs) | `StickerOcrState` | 贴图内 OCR 识别与覆盖层 |
| [crates/cbx-app/src/shell/pin_persistence.rs](../crates/cbx-app/src/shell/pin_persistence.rs) | `PersistedPinSticker`、`persist_pin_stickers`、`restore_persisted_pin_stickers`、`drain_pin_sticker_signals` | 贴图位置/缩放/透明度/旋转/翻转/模式持久化、关闭信号排空与重启恢复 |

### 2.2 统一窗口生命周期管理

所有通过任意入口打开的贴图窗口均注册到 `shell.pin_stickers`，统一响应以下操作：

- `toggle_all_stickers_hidden`：一键隐藏/恢复全部贴图，隐藏时释放可重载贴图的 GPU 纹理并解绑 `WindowRole::PinSticker`（见 [crates/cbx-app/src/shell/screenshot/mod.rs](../crates/cbx-app/src/shell/screenshot/mod.rs)）。
- `release_all_stickers_click_through`：批量解除全部贴图的鼠标穿透（见 [crates/cbx-app/src/shell/screenshot/mod.rs](../crates/cbx-app/src/shell/screenshot/mod.rs)）。
- `sync_pin_stickers_theme`：统一同步明暗主题（见 [crates/cbx-app/src/shell/popup_coordinator.rs](../crates/cbx-app/src/shell/popup_coordinator.rs)）。
- `refresh_pin_stickers_from_storage`：历史记录或后台 OCR 更新后刷新对应贴图（见 [crates/cbx-app/src/shell/popup_coordinator.rs](../crates/cbx-app/src/shell/popup_coordinator.rs)）。
- `close_all_pin_stickers`：批量释放 GPU 资源、关闭窗口并解绑角色（见 [crates/cbx-app/src/shell/popup_coordinator.rs](../crates/cbx-app/src/shell/popup_coordinator.rs)）。

另外，全局热键“贴最新剪贴板”入口 `pin_latest_clipboard`（[crates/cbx-app/src/shell/screenshot/mod.rs](../crates/cbx-app/src/shell/screenshot/mod.rs)）并未另写逻辑，而是直接调用原版剪贴板贴图入口 `open_pin_sticker`。

### 2.3 汇聚链路示意图

```mermaid
flowchart LR
    A["剪贴板历史 / Ctrl+T / pin_latest_clipboard / 重启恢复"] --> B["open_pin_sticker_inner\n(popup_coordinator.rs)"]
    C["截图选区点击贴图\n(execute_pin_action)"] --> D["open_pin_sticker_from_screenshot\n(screenshot/mod.rs)"]
    C --> E["后台线程: PNG 编码 +\nengine.ingest_event"]
    E -->|"attach_ingested_clip_to_sticker"| F["PinStickerView\n(ClipItemId 已绑定)"]
    B --> F
    D -->|"ClipItemId(0) 占位瞬时上屏"| F
    F --> G["shell.pin_stickers\n(WindowRole::PinSticker)"]
    G --> H["统一渲染 / 缩放 / 标注 / OCR /\n菜单 / 穿透 / 隐藏 / 持久化"]
```

---

## 3. 两条开窗入口对比

| 维度 | 剪贴板历史贴图 | 截图内贴图 |
| :--- | :--- | :--- |
| **入口函数** | `open_pin_sticker`、`open_pin_sticker_with_restore`、`open_pin_sticker_inner`（[popup_coordinator.rs](../crates/cbx-app/src/shell/popup_coordinator.rs#L1110-L1413)） | `execute_pin_action`（[screenshot/actions.rs](../crates/cbx-app/src/shell/screenshot/actions.rs#L755-L848)）→ `open_pin_sticker_from_screenshot`（[screenshot/mod.rs](../crates/cbx-app/src/shell/screenshot/mod.rs#L633-L850)） |
| **触发来源** | 历史列表右键菜单、预览底栏/快捷键 `PinToScreen`、全局热键 `pin_latest_clipboard`、应用启动恢复 | 截图覆盖层动作 `ScreenshotAction::Pin` |
| **数据来源** | 按 `ClipItemId` 从存储加载（支持图片、文本、富文本、代码、色卡、文件） | 直接从当前帧裁剪并合成标注的内存 BGRA 缓冲构造 `CachedGpuImage` 立即上屏 |
| **呈现模式** | 由 `pin_sticker_mode_for_kind` 决定：图片默认 `FramelessCapture`，其余默认 `Card`（恢复场景沿用持久化 `frameless`；右键可随时切换） | 固定以 `PinStickerMode::FramelessCapture` 启动 |
| **初始位置与尺寸** | 按当前显示缩放或 UI 缩放计算基准尺寸，屏幕居中级联偏移（恢复场景则钳制到历史持久化坐标） | **原地 1:1 贴图**：按选区 `logical_origin` / 物理坐标精确落位（先设置 `WindowBounds`，开窗后再尝试原生 `move_window_logical_origin_to` / `move_window_visual_to`） |
| **与历史库及持久化关系** | 记录已在历史库内，开窗即有真实 `ClipItemId`，可立即持久化；若开启 `pin_hide_panel_after_pin` 则贴图后收起主面板 | 先用 `ClipItemId(0)` 占位开窗，并行在后台编码 PNG 并 `ingest_event`；入库成功后经 `attach_ingested_clip_to_sticker` 回绑真实 `ClipItemId` 并触发 `persist_pin_stickers` |

---

## 4. 现有设计合理性评估

### 4.1 统一 `PinStickerView` 引擎是正确的

对用户而言，贴在屏幕上的浮窗无论来自剪贴板历史还是截图，都期望获得一致的滚轮缩放、透明度调节、旋转/翻转、二次标注、OCR、鼠标穿透、全局隐藏与重启恢复能力。共用 `PinStickerView` 和 `shell.pin_stickers` 从根本上避免了 UI、交互与生命周期管理的双份维护。

### 4.2 保留双入口（尤其是截图零延迟内存开窗）是合理的

截图贴图的核心体验在于 **0 延迟 1:1 原地贴图**。如果为了“绝对单一入口”而强行等待 PNG 编码及 SQLite/CAS 落盘后再走 `open_pin_sticker(item_id)`，在高分辨率显示器大图场景下会产生明显延迟和闪烁。

同时，下游代码对截图贴图尚未回绑时的 `ClipItemId(0)` 过渡态已经做了较完善的保护：

- **防隐藏变白**：`release_gpu_resources_for_hide`（[sticker_image.rs](../crates/cbx-app/src/shell/sticker_image.rs#L206-L214)）仅在 `id.0 != 0 || edited_png.is_some()` 时释放纹理，避免未落盘的内存图被回收后变空白。
- **支持即时标注与导出**：`load_source_png_bytes` 与 `load_source_bgra`（[sticker_image.rs](../crates/cbx-app/src/shell/sticker_image.rs#L261-L300)）在 `id.0 == 0` 时会直接回退读取当前 `CachedGpuImage` 中的 BGRA 像素。
- **跳过未落盘占位持久化**：`persist_pin_stickers`（[pin_persistence.rs](../crates/cbx-app/src/shell/pin_persistence.rs#L401-L403)）跳过 `id.0 <= 0` 的占位贴图，等待 `attach_ingested_clip_to_sticker` 完成绑定后再统一写入 `pinned_stickers.json`。

---

## 5. 建议的 3 项轻量收口重构（按优先级）

### P1：合并重复的开窗样板代码

- **现状**：`open_pin_sticker_inner`（[popup_coordinator.rs](../crates/cbx-app/src/shell/popup_coordinator.rs#L1235-L1413)）与 `open_pin_sticker_from_screenshot`（[screenshot/mod.rs](../crates/cbx-app/src/shell/screenshot/mod.rs#L698-L828)）重复了约 110 行几乎完全相同的逻辑，包括：
  - 分配 `sticker_id` 并构造 `WindowOptions` / `apply_borderless_window_chrome` / `resolve_window_role_app_id(..., WindowRole::PinSticker)`
  - 构造 `on_close`、`on_close_all` 回调与 `cx.open_window` 流程
  - 绑定 `schedule_pin_sticker_window_bind`、推入 `shell.pin_stickers` 以及在窗口创建失败或控制器已销毁时调用 `unbind_window_role`
- **风险**：后续调整贴图窗口属性（圆角、Wayland `app_id`、聚焦/阴影策略或角色生命周期）时，容易只改一处导致两端行为漂移。
- **建议改法**：抽取公共辅助方法 `spawn_pin_sticker_window(...)`，两个入口只负责各自准备 `PinStickerPayload`、初始 `WindowBounds` 与开窗后的差异化回调（截图侧执行原生精准落位；剪贴板侧执行 `apply_restored_state`、`persist_pin_stickers` 与 `pin_hide_panel_after_pin`）。

### P2：消除 `25 × 8ms` 轮询回绑 `ClipItemId` 的竞态

- **现状**：`execute_pin_action`（[screenshot/actions.rs](../crates/cbx-app/src/shell/screenshot/actions.rs#L835-L848)）在后台入库完成后，用最多重试 25 次、每次间隔 `8ms`（合计 `200ms`）的轮询等待窗口注册完成并调用 `attach_ingested_clip_to_sticker`。
- **风险**：在低配设备或系统高负载下，如果 `open_window` 耗时超过 `200ms`，回绑会静默退出。该贴图会长期停留在 `ClipItemId(0)`，不仅影响应用重启后的持久化恢复，也会持续占用内存像素无法通过隐藏释放纹理。
- **建议改法**：在 `ShellController` 中维护一个轻量的 `pending_sticker_clips: HashMap<u64, ClipItemId>`：
  - 若后台入库先完成且目标 `sticker_id` 尚未登记在 `pin_stickers` 中，则暂存进 `pending_sticker_clips`；
  - 若目标窗口已登记，则直接绑定并触发持久化；
  - 当 `open_task` 完成并将贴图登记进 `pin_stickers` 时，立即从 `pending_sticker_clips` 取出并消费绑定。
  - 若贴图在入库完成前已被用户关闭，可在关闭分支清理对应键（或按 `sticker_id` 自然失效）。

### P3：处置未接线的配置项 `screenshot_auto_pin_frameless`

- **现状**：[crates/cbx-model/src/settings.rs](../crates/cbx-model/src/settings.rs#L699) 定义了 `screenshot_auto_pin_frameless: bool`（默认值 `true`），但在 `cbx-app` 中没有任何读取点；`open_pin_sticker_from_screenshot`（[screenshot/mod.rs](../crates/cbx-app/src/shell/screenshot/mod.rs#L725)）直接写死了 `PinStickerMode::FramelessCapture`。
- **建议改法（二选一）**：
  - **推荐（若产品确认截图贴图默认始终无边框）**：按仓库“一步到位去死代码”原则直接移除 `screenshot_auto_pin_frameless` 字段及其默认值/测试断言。
  - **若确实希望开放用户开关**：在 `open_pin_sticker_from_screenshot` 中按该字段切换 `FramelessCapture` / `Card`，并在设置页补齐对应开关项。

---

## 6. 后续收口改动验收清单

实施上述 3 项收口（或其中任一项）时，建议覆盖以下核验点：

1. **剪贴板历史贴图回归**：图片/文本/色卡/文件均可正常贴图；`pin_hide_panel_after_pin` 行为不变；重启后可按原位置与状态恢复。
2. **截图原地贴图回归**：截图后点击贴图能 0 延迟原地 1:1 落位，无闪烁、无偏移；完成后在历史列表出现对应图片，且重启应用后该贴图能被正确恢复。
3. **过渡态与竞态验证**：在入库早于开窗登记完成时（可通过单元测试验证 `pending_sticker_clips` 逻辑），`ClipItemId` 仍能必达回绑并触发持久化。
4. **生命周期统一性验证**：同时存在“剪贴板贴图”和“截图贴图”时，全局隐藏/显示、解除鼠标穿透、主题切换、全部关闭均作用于全部贴图，且 `WindowRole::PinSticker` 绑定与解绑成对。
5. **工程门禁**：按 [AGENTS.md](../AGENTS.md) 执行 `cargo fmt --all -- --check`、`cargo check --workspace --all-targets`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`。
