# ClipboardX macOS 端 Bug 审查报告

> - **审查分支**：`snipaste`（基线提交 `ca28840`）
> - **审查日期**：2026-12-23
> - **验证环境**：macOS `15.7.7`（`24G720`）
> - **文档性质**：基于源码与运行时 API 行为核查的问题清单，不包含代码改动；修复前请先结合 [LESSONS.md](../LESSONS.md) 与 [docs/code-standards.md](code-standards.md) 落地。

---

## 0. 核心结论与优先级总表

macOS 端底层 FFI 与平台隔离设计本身较为完善，但当前分支在**窗口关闭闭环、设置页并发改窗、贴图拖拽线程安全、无边框样式掩码、多屏贴图首帧定位与 macOS 标准快捷键**上存在 6 类明显问题：

| 编号 | 级别 | 模块 | 问题摘要 |
| --- | --- | --- | --- |
| **M-01** | **P0** | 贴图拖拽 (`PinSticker`) | 直接调用 `window.start_window_move()`，持有非可重入 `parking_lot::Mutex` 时同步调 `performWindowDragWithEvent:`，存在主线程死锁与 ObjC 异常风险 |
| **M-02** | **P1** | 窗口关闭闭环 & 设置页 | 无边框自绘窗口无系统红黄绿三键；精简模式省略 `btn-close`；设置页 `×`/`<`/`Esc` 仅返回历史页不关窗；「开源致谢」子页漏掉 `×`；点外部不收起 |
| **M-03** | **P1** | 设置页打开链路 | 隐藏态/精简态打开设置时同时派发 `spawn_atomic_drawer_expand` 与 `schedule_placement` 两个异步改窗任务，存在并发 frame 竞态 |
| **M-04** | **P1** | macOS 窗口 Chrome | 主面板、贴图、悬停预览、右键菜单未剥离 `NSWindowStyleMask::Titled`，残留隐形标题栏区域并可能干扰点击/边框 |
| **M-05** | **P2** | 截图直接贴图 & 多屏 | 打开贴图窗口时未传目标 `display_id`，依赖打开后异步校正坐标，跨屏/异构 DPI 下易出现首帧闪跳 |
| **M-06** | **P2** | macOS 标准快捷键 | 未绑定 `Cmd+W`（关闭浮窗/设置/贴图）与 `Cmd+,`（打开设置），不符合 macOS 菜单栏应用操作习惯 |

---

## 1. M-01（P0 · 死锁与崩溃风险）：贴图拖拽走未加保护的 `window.start_window_move()`

### 代码事实
- 能力位 `crates/cbx-model/src/capabilities.rs:516` 将 macOS 的 `toolkit_window_move_for_stickers` 设为 `true`。
- 贴图拖拽入口 `crates/cbx-app/src/shell/pin_sticker.rs:1252` 调用 `start_sticker_window_drag(window)`。
- `crates/cbx-app/src/platform_bridge.rs:340-344` 在该能力位为 `true` 时直接调用 GPUI 的 `window.start_window_move()`。
- 上游 `gpui-pre-macos/src/window.rs`（`start_window_move`，L2597–2609）**在持有 `self.0.lock()`（非可重入 `parking_lot::Mutex`）的情况下**，直接同步执行：
  ```objc
  [window performWindowDragWithEvent:[NSApp currentEvent]];
  ```
- 同文件 `window_did_move`（L3691–3699）会再次调用 `window_state.as_ref().lock()`。一旦系统在拖拽回调中触发 `windowDidMove`，将直接导致主线程自锁（界面卡死转彩虹圈）；且当 `[NSApp currentEvent]` 不是目标窗口的 `NSEventTypeLeftMouseDown` 时，AppKit 会抛出 Objective-C 异常。

### 对比：主面板已有的正确防护
- 主面板拖拽已在 `crates/platform/cbx-platform-macos/src/window.rs:272-294`（`select_macos_window_drag_strategy`）与 `crates/platform/cbx-platform-macos/src/window.rs:789-830`（`begin_native_window_drag`）中实现防护：
  1. 在 GPUI 借用释放后的异步上下文执行；
  2. 校验窗口存活可见、鼠标左键按下、`event.type == NSEventTypeLeftMouseDown` 且 `event.windowNumber == target_win_num`；
  3. 条件不满足时回退到 `run_interactive_drag_session` 手动 tracking。

### 修复方向
1. 在 `WindowFrameBackend` 中提供按 `NativeWindowHandle` 发起安全窗口拖拽的能力（或复用 `cbx-platform-macos` 的安全拖拽/手动 tracking 会话）。
2. 将 `PlatformCapabilities::macos_cocoa` 的 `toolkit_window_move_for_stickers` 设为 `false`，让贴图统一走安全拖拽通道。
3. 补测：连续快速拖动贴图、从非 `LeftMouseDown` 触发拖拽、跨屏拖动贴图均不卡死且不抛异常。

---

## 2. M-02（P1 · 交互缺陷）：窗口关闭闭环缺失与设置页无直接关窗入口

> 对应用户反馈：「打开设置的，没有关闭按钮，只有放大缩小？」

### 代码事实
1. **无原生 macOS 交通灯按钮**：
   - 全仓窗口统一经过 `apply_borderless_window_chrome`（`crates/cbx-app/src/platform_bridge.rs:406-416`）设 `titlebar = None`、`WindowBackgroundAppearance::Transparent`，主面板与浮窗使用 `WindowKind::PopUp`（`crates/cbx-app/src/shell/mod.rs:695-711`）。
   - 在 macOS `15.7.7` 实测 `NSPanel` 以 `styleMask = Titled | FullSizeContentView | NonactivatingPanel`（`0x8081`）创建时，`standardWindowButton:` 的 Close / Miniaturize / Zoom 均返回 `NULL`，因此不存在原生红黄绿三键。
2. **单栏精简模式（`slim_visual`）没有关闭按钮**：
   - `crates/cbx-app/src/history/chrome.rs:294-312` 仅渲染 `brand_pin_slot` + `search_box` + `[toolbox_btn, compact_btn]`，**省略了 `btn-close`**。
   - 仅双栏模式（`crates/cbx-app/src/history/chrome.rs:620-637`）渲染 `[toolbox_btn, compact_btn, settings_btn, close_btn]`。
   - 若用户从精简模式打开设置再返回，顶栏只会出现「工具箱(滑块)」与「展开/收起」按钮，缺乏直观关闭入口。
3. **设置页（`SettingsView`）没有真正关闭/隐藏窗口的按钮**：
   - 常规设置页右上角 `settings-back-btn`（`crates/cbx-app/src/settings/mod.rs:1081-1089`）、左上角 `settings-sidebar-back-btn`（`crates/cbx-app/src/settings/mod.rs:781-802`）以及 `Esc`（`crates/cbx-app/src/settings/mod.rs:714-741`）全部调用 `close_settings()` → `exit_settings()`（`crates/cbx-app/src/shell/capsule_morph.rs:1188-1197`），只会切回剪贴板历史页，**不会关闭或隐藏窗口**。
   - 「关于 → 开源致谢」子页 `render_full_island_credits`（`crates/cbx-app/src/settings/about.rs:999-1072`）漏掉了右上角 `×` 关闭按钮。
   - 设置页默认 `blur_exempt = true`（`crates/cbx-app/src/shell/focus_controller.rs:844-845`），点击外部区域不会自动隐藏。

### 修复方向
1. 明确单栏精简模式的关闭入口（补齐轻量关闭按钮，或在顶栏交互规范中与双栏保持一致）。
2. 设置页明确区分「返回历史（`<`）」与「关闭/收起面板（`×`）」，避免用户按 `×` 却停留在历史页。
3. 为 `render_full_island_credits` 补齐右上角 `settings_close_button`，与 `render_full_island_release_notes` 保持一致。
4. 若用户在某特定操作路径上仍看到系统原生的放大/缩小（绿/黄按钮）而缺少红色关闭键，应单独复现并确认窗口创建时是否走了非预期 `WindowOptions`。

---

## 3. M-03（P1 · 布局竞态）：从隐藏态/精简态打开设置时的双异步改窗冲突

### 代码事实
- 当主窗口已存在且处于隐藏态或精简宽度时，`ShellController::ensure_window`（`crates/cbx-app/src/shell/mod.rs:509-511`）调用 `ws.open_settings_target(target, window, cx)`。
- `open_settings_target` 在当前宽度小于 `dual_width` 时会调用 `spawn_atomic_drawer_expand`（`crates/cbx-app/src/shell/effect_executor.rs:1219-1410`），派发**第一个**异步窗口拉伸任务。
- 紧接着 `crates/cbx-app/src/shell/mod.rs:574-599` 在满足 `was_hidden || reposition_to_cursor || relocate_to_cursor` 时，又调用 `self.schedule_placement(target_bounds, Some(show_act), cx)`，派发**第二个**异步改窗/定位任务。
- 两个异步任务并发修改同一 `NSWindow` 的 frame，若窗口最终停留在窄宽度或被旧尺寸覆盖，`settings-content-island`（带 `overflow_hidden`）右侧的 `×` 按钮会被裁切或错位。

### 修复方向
1. 在 `ensure_window` 中将「重新定位 + 目标宽度/高度 + 显窗动作」收敛到**单一**几何任务：在 `was_hidden` 等直接跳变的场景下跳过 `spawn_atomic_drawer_expand` 动画，直接以目标双栏尺寸与位置一步到位。
2. 仅在窗口已可见且需要做可见过渡动画时才启动 `spawn_atomic_drawer_expand`，避免与 `schedule_placement` 并行竞争。

---

## 4. M-04（P1 · 视觉与命中区风险）：非截图窗口未剥离 `NSWindowStyleMask::Titled`

### 代码事实
- 上游 `gpui-pre-macos/src/window.rs`（L1170–1182）在 `titlebar: None` 时仍会设置 `NSWindowStyleMask::Titled | NSWindowStyleMask::FullSizeContentView`（对 `WindowKind::PopUp` 另加 `NonactivatingPanel`），且默认 `native_titlebar_visible: true`。
- 截图覆盖层已在 `crates/platform/cbx-platform-macos/src/ffi/overlay_window.rs:226-231` 主动通过 `setStyleMask:` 剥离 `Titled` 位，并在 L262–264 调用 `restore_window_first_responder_from_handle` 恢复 `firstResponder`。
- 但主面板、贴图、悬停预览与右键菜单走的 `apply_transparent_custom_shadow_chrome`（`crates/platform/cbx-platform-macos/src/ffi/appkit.rs:822-841`）仅设置了 `setOpaque: NO`、`clearColor`、`masksToBounds: NO` 与 `setHasShadow: NO`，**未剥离 `NSWindowStyleMask::Titled`**。
- 残留 `Titled` 位可能保留隐形 AppKit 标题栏容器区域，受系统标题栏点击延迟/双击判定干扰，并容易在不同 macOS 版本上引发顶部 1px 边框或命中区异常。

### 修复方向
1. 评估在 `apply_transparent_custom_shadow_chrome` 中对无原生标题栏的 macOS `NSPanel` 统一剥离 `Titled` 位（保留 `NSWindowStyleMaskNonactivatingPanel`），并在变更后按 `overlay_window.rs` 做法恢复 `firstResponder`。
2. 回归核验以下约束不退化：
   - `is_main_panel_style`（仅检查 `NonactivatingPanel` 位）；
   - `setContentMinSize:` 与 8 边无边框缩放；
   - 输入框打字、CJK IME 组合输入与 `keyDown:` 响应链；
   - 悬停预览与右键菜单外阴影及透明度。

---

## 5. M-05（P2 · 多屏体验）：截图直接贴图首帧位置跳变

### 代码事实
- 截图直接贴图 `crates/cbx-app/src/shell/screenshot/mod.rs:700-720` 创建 `WindowOptions` 时传入了全局 top-left 坐标 `WindowBounds::Windowed(...)`，但未设置 `display_id`（保持 `None`）。
- 同文件 L789–799 在窗口打开完成回调里才异步调用 `move_window_logical_origin_to`（失败则回退 `move_window_visual_to`）纠正到真实位置。
- 常规贴图入口 `crates/cbx-app/src/shell/popup_coordinator.rs:1288-1302` 同样未在 `WindowOptions` 中显式指定 `display_id`（恢复持久化位置时）。
- 在副屏或高度不同的异构多屏环境下，打开瞬间贴图会先闪现到错误位置，再跳变到目标坐标。

### 修复方向
1. 截图贴图与持久化恢复贴图在 macOS 上优先采用 `show: false` 延迟显窗，完成坐标定位后再 `orderFrontRegardless`；或
2. 在创建 `WindowOptions` 时按目标坐标正确填充 `display_id` 与该屏幕相对坐标。

---

## 6. M-06（P2 · 平台习惯缺失）：缺少 macOS 标准 `Cmd+W` / `Cmd+,` 快捷键

### 代码事实
- 全局窗口根绑定 `crates/cbx-ui-primitives/src/window_root.rs:25-35` 仅注册了 `tab`、`shift-tab`、`ctrl-c`、`cmd-c`。
- 设置页按键捕获 `crates/cbx-app/src/settings/mod.rs:714-741` 仅处理 `escape`（且热键录制未激活时调用 `close_settings()` 返回历史页）。
- 在 `NSApplicationActivationPolicyAccessory` 菜单栏常驻模式下，macOS 用户习惯通过 `Cmd+W` 关闭当前浮窗/设置/贴图、通过 `Cmd+,` 打开设置，目前均无响应。

### 修复方向
1. 在 `BorderlessWindowRoot` 或对应视图上下文补齐 `Cmd+W`（尊重平台修饰键能力位，不硬编码 `target_os`）：
   - 设置页：退出设置或关闭面板（与 M-02 交互方案统一）；
   - 贴图窗口：关闭当前贴图；
   - 主面板：隐藏/收起至胶囊。
2. 在主面板活跃时补齐 `Cmd+,` 打开设置页（处于热键录制态时不抢占）。

---

## 7. 推荐修复批次与验收清单

### Batch 1：高危稳定性与窗口闭环（优先）
- [ ] **M-01**：贴图拖拽切换至安全拖拽通道，macOS 上关闭 `toolkit_window_move_for_stickers`
- [ ] **M-02**：补齐单栏关闭按钮与「开源致谢」子页 `×` 按钮；统一设置页 `<` 与 `×` 语义
- [ ] **M-03**：消除隐藏态/精简态打开设置时的双异步改窗竞态

### Batch 2：macOS 原生体验打磨
- [ ] **M-04**：评估并统一剥离非标题栏 `NSPanel` 的 `NSWindowStyleMask::Titled` 位并恢复 `firstResponder`
- [ ] **M-05**：截图贴图与持久化恢复贴图实现首帧无跳变定位
- [ ] **M-06**：补齐 `Cmd+W` 与 `Cmd+,` 标准快捷键

### 门禁与实机验收
- [ ] `cargo fmt --all -- --check`
- [ ] `cargo check --workspace --all-targets`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace`（含架构公理与文档同步门禁）
- [ ] macOS 实机验证：
  - 精简模式 / 双栏模式 / 设置各子页（含「开源致谢」「更新日志」）均可明确关闭与返回，无右侧裁切；
  - 连续拖动图片/文本贴图及跨屏拖动不卡死、不闪退；
  - 副屏截图直接贴图无首帧闪跳；
  - `Cmd+W`、`Cmd+,`、`Esc` 与 CJK 中文输入法均正常。
