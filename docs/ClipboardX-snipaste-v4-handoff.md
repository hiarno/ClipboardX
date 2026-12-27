# ClipboardX · snipaste-v4 截图与贴图优化接力记录

记录日期：2026-12-28（北京时间）

用途：交接 macOS 上的代码审查与修复结果，指导下一台 Windows 真机完成编译、回归测试、问题修复以及最终验收。本文为独立过程记事，不作为仓库正式架构契约提交入库。

## 1. 目标与当前状态

- 基于 `snipaste-v3` 优化 Windows 截图、贴图体验，尽量对齐 macOS 已有功能，同时保留平台原生差异。
- 当前本地分支：`snipaste-v4`。
- 基线：`snipaste-v3` 和 `snipaste-v4` 的 HEAD 均为 `d4d6fc57933d48e5c12f03a30164fecfd3c2eb93`。
- V4 优化目前是 **17 个已跟踪文件的未提交工作区修改**；V3 未修改；未 Commit、未 Push。单纯切换 V4 分支无法获得这些修改。
- 本轮实际宿主机：Apple Silicon macOS 15.7.7（24G720），Rust/Cargo 1.100.1。项目最低 Rust 版本为 1.94，Edition 2024。
- 已设置一次性继续任务，预定 2026-12-28 07:53（北京时间）。定时执行环境是否有本地项目访问权限尚待确认。
- 总结：主要代码修复已落地，**尚未达到发布门禁**。Windows 原生实现未完成交叉编译或真机验收；macOS Vision OCR 和全量应用测试各有失败项。

## 2. 开发过程与处理结果

| 编号 | 原始问题 | 本轮变更 | 状态 |
|---|---|---|---|
| 01 | F3 使用 UI 快照首条，置顶和搜索筛选可能让 F3 贴出错误内容 | 在存储及 Engine Actor 增加最新活动历史 ID 查询，按 `updated_at DESC, id DESC` 取值，不受 UI 过滤与置顶排序影响 | 已修复、回归通过。语义是最新已入库活动历史项，并不保证尚未被捕获的系统剪贴板内容 |
| 02 | Windows 获取屏幕帧时未兑现 `exclude_own_windows` 契约 | 为可见自有非贴图窗口临时设置捕获亲和性，DWM 同步后抓帧，RAII 恢复；保留已知保护状态及未受保护贴图，吸附排除受保护贴图 | 已修改，Windows 真机待验收。不能预先保证所有 Win32/GDI/DWM 环境能正确显示被排除窗口后方内容 |
| 03 | Windows 贴图方向键微调在 GPUI 借用期间同步调用 SetWindowPos，可能发生重入 | 发送自定义窗口消息，由窗口所属线程读取实际位置及 DPI 后移动；通用回退移出 UI 借用 | 已修改，Windows 原生键盘移动待验收 |
| 04 | Windows 截图原位贴图可能先显示再移动，定位失败未被充分处理 | 扩展 positioned-show 契约，Windows 截图贴图隐藏创建、物理坐标定位，再原生显示；失败进入清理路径 | 已修改，等待验证位置、白闪和焦点（不声称已消除所有闪烁） |
| 05 | 隐藏全部贴图后的新建/关闭会话，可能使全局隐藏状态失真 | 创建贴图时恢复隐藏的贴图组；关闭最后一张或关闭全部时复位隐藏状态 | 正常生命周期已优化；主动新建贴图时恢复全部贴图是本轮 UX 决策，待确认；原生显隐失败/回调竞态仍需实测 |
| 06 | 截图复制、贴图或保存失败/取消后丢失已选区域与标注 | 保留 pending preview，失败时 FSM 恢复已选状态、重新允许提交；保存异步编码写入、文件对话框期间暂时隐藏遮罩，取消或失败恢复；会话 generation 检查防止旧任务影响新截图 | 回归覆盖了贴图失败恢复、重试复制及标注保留。真实剪贴板失败、保存取消/权限错误仍待原生实测 |
| 07 | macOS Vision 原生 OCR 测试报 `Vision performRequests returned NO` | 排查只运行文字识别、临时移除条码请求的实验后，错误仍存在；实验修改已还原 | 未解决。不能据此认定仅是系统权限或沙箱原因；不保留未经验证的 OCR 实现变更 |

### 2.1 修改文件索引（仓库相对路径）

- F3：`crates/cbx-storage/src/history_queries.rs`、`crates/cbx-engine/src/actor.rs`、`crates/cbx-engine/tests/hot_index_and_actor_proptest.rs`。
- 截图恢复：`crates/cbx-app/src/shell/screenshot/{mod,actions,overlay_view,commit_tests}.rs`、`crates/cbx-shell-fsm/src/screenshot_fsm.rs`。
- 贴图生命周期及位置：`crates/cbx-app/src/shell/{pin_persistence,popup_coordinator}.rs`。
- 平台显示：`crates/platform/cbx-platform-win/src/display.rs`。
- 平台窗口：`crates/platform/cbx-platform-win/src/window.rs`、`crates/platform/cbx-platform-win/src/ffi/win32_hwnd.rs`、`crates/platform/cbx-platform-shared/src/window_frame.rs`、`crates/platform/cbx-platform-macos/src/window.rs`。
- 正式契约同步：`docs/subsystems/platform-isolation.md`、`docs/subsystems/regression-invariants.md`。

共 17 个跟踪文件；记录时差异为 487 行新增、133 行删除（以接手时 `git diff --stat` 为准）。未引入新 Crate / 新依赖。

## 3. 已执行验证与证据

以下是原机已实际执行的结果，不代表 Windows 原生代码已编译。测试使用项目 `ci` profile 和离线缓存。

| 验证 | 结果 |
|---|---|
| `cargo fmt --all -- --check` | 通过（稳定版 rustfmt 提示 nightly 专属配置项不可用，不影响退出状态） |
| `cargo check --offline --workspace --all-targets --profile ci` | 通过；最终小幅保存逻辑调整后 Clippy 及测试重新编译通过 |
| `cargo clippy --offline --workspace --all-targets --profile ci -- -D warnings` | 通过 |
| `cargo test --offline --profile ci -p cbx-app --bin clipboardx shell::screenshot` | 37/37 |
| `cargo test --offline --profile ci -p cbx-app --bin clipboardx shell::pin_` | 15/15 |
| `cargo test --offline --profile ci -p cbx-model --test architecture_axioms` | 33/33 |
| `cargo test --offline --profile ci -p cbx-platform-shared -p cbx-shell-fsm` | 323/323（各测试二进制累计） |
| `cargo test --offline --workspace --profile ci` | 退出失败。应用测试 442 通过、1 失败，未继续完成其余工作区全部门禁 |
| `cargo check --offline -p cbx-platform-win --target x86_64-pc-windows-msvc --profile ci` | 未能编译：离线缓存缺少 `chrono v0.4.46`，不是已确认的源代码编译错误，也不是交叉编译通过 |
| macOS Vision OCR 专项 | 失败，文字识别单独运行仍然失败 |
| `git diff --check` | 通过 |

### 3.1 红绿回归证据

- `latest_history_ignores_pin_order_and_current_view_filter`：故意恢复旧的置顶优先查询，返回旧 ID 1 而非新 ID 2，测试失败；恢复修复后通过。
- `headless_screenshot_pin_commit_preserves_text_annotation`：故意让恢复后的 `emitted` 保持 true，测试在 `assert!(!ov.emitted)` 失败；恢复后通过。验证失败后保留标注并可重新提交。

### 3.2 未通过项目与原机日志

- `headless_sync_tests::headless_lan_drop_modal_lifecycle_http_ingest_and_immediate_port_release`：`headless_sync_tests.rs:356` 断言 `test_is_lan_drop_running()` 失败。此前原机环境存在本地 loopback bind 权限限制；需在正常环境复验并确认根因，不以环境猜测豁免门禁。
- `system::tests::native_vision_ocr_recognizes_multiline_text_without_swift_subprocess`：`Vision OCR failed: Vision performRequests returned NO`，需要 macOS 真机独立排查。
- 日志位于原机临时目录 `/tmp`：`cbx-v4-final-{fmt,check,clippy,tests,screenshot,pin,architecture,shared,win}.log`，`cbx-v4-latest-{red,green}.log`、`cbx-v4-retry-{red,green}.log`、`cbx-v4-vision-text-only.log`。这些临时日志不会随分支自动迁移，本记录已保留核心结果。

## 4. 将当前代码带到 Windows（务必先做）

当前 V4 没有提交，远端分支也未由本轮推送。以下选一项：用户授权后提交并通过自己的 Git 流程同步；或导出补丁，经可信渠道迁移。不要假设远端已经有修复，不要擅自 push/tag/release。

### 4.1 不提交方式：导出补丁（在原 Mac 的仓库根目录）

```bash
git status --short --branch
git diff --check
git diff --binary HEAD > "$HOME/ClipboardX-snipaste-v4.patch"
shasum -a 256 "$HOME/ClipboardX-snipaste-v4.patch"
```

此命令输出当前已跟踪文件的修改。若后续增加未跟踪文件，另行核对并迁移，不能假设补丁包括它们。通过用户授权的文件传输渠道将 patch 和本 Markdown 传到 Windows；确认 SHA-256 一致。

### 4.2 Windows 仓库根目录（PowerShell）

先准备干净工作区，以避免覆盖其他正在开发的文件。核实基线、分支是否存在且是否有未提交工作，不能在有冲突时硬重置。

```powershell
git status --short --branch
git log -1 --oneline
git branch --list snipaste-v4
# 如果本机尚无 V4，在确认该基线已存在、工作区干净时才创建：
git switch -c snipaste-v4 d4d6fc57933d48e5c12f03a30164fecfd3c2eb93
# 如果已有 V4，改用 git switch snipaste-v4，并检查 HEAD/工作区。
# 仅当 V4 尚未包含本次修改时应用补丁（替换路径）：
$patch = 'C:\path\to\ClipboardX-snipaste-v4.patch'
Get-FileHash -Algorithm SHA256 $patch
git apply --check $patch
git apply $patch
git diff --check
git diff --stat
git status --short --branch
```

预期在同一基线、未叠加新改动时显示 17 个文件修改。如果 V4 已经包含对应提交，跳过应用 patch。出现冲突立即停下进行差异核对，不使用 `git reset --hard` 或 `git clean -fd` 来解决。

## 5. Windows 真机准备与门禁

- 建议 Windows 11 x64（记录系统具体版本）；最好有两块不同缩放率的显示器。只有一块也可以先验证核心流程，多屏项标记未验证。
- 使用已安装的 Rust MSVC 工具链（项目要求 Rust >= 1.94）、Visual Studio C++ Build Tools 和 Windows SDK；真实交互式桌面，而不是仅无头运行。
- 使用正常网络下载依赖（原机仅离线缓存缺包）；阅读 `AGENTS.md`、`LESSONS.md`、`docs/code-standards.md`、`docs/subsystems/README.md`、`docs/subsystems/platform-isolation.md` 和 `docs/contributors.md`。禁止放宽架构/Lint 或跳过失败项冒充通过。
- 若已有正在运行的 ClipboardX，妥善退出旧实例再运行测试实例，避免全局热键和单实例锁冲突。使用测试数据目录；不污染用户实际历史数据库。实际剪贴板测试只用合成文本/图片，不用密码、业务数据等敏感内容。

```powershell
rustc --version
cargo --version
rustup show active-toolchain
cargo check -p cbx-platform-win --all-targets
cargo fmt --all -- --check
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
cargo test -p cbx-app --bin clipboardx shell::screenshot
cargo test -p cbx-app --bin clipboardx shell::pin_
cargo test -p cbx-model --test architecture_axioms
```

完成编译与测试后，以真实桌面启动隔离数据的 V4：

```powershell
$testData = Join-Path $env:TEMP ('ClipboardX-v4-test-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
cargo run -p cbx-app --bin clipboardx -- --data-dir $testData
```

以实际设置显示的快捷键为准：新配置默认 F1 截图、F3 贴图，截图工具支持 T（贴图）、Ctrl+C/Enter（复制）、Ctrl+S（保存）、O（识别）。隐藏全部贴图的快捷键从设置确认，不假定固定值。

## 6. Windows 真机手工验收清单

每项记录 PASS / FAIL / NOT RUN，附测试条件与实际现象。前六组是 V4 高优先级回归，后两组为完整性检查。禁止将没有执行的项记为通过。

### P0-A：F3 与历史一致性

- [ ] 复制测试文本 A，等待历史入库并置顶 A；再复制测试文本 B。F3 应显示 B，而不是 A。
- [ ] 历史 UI 搜索只匹配 A、切到图片/收藏/分组筛选后，F3 仍应显示最新已入库的活动记录 B。
- [ ] 分别复制纯文本、合成图片；验证 F3 与最新历史内容一致。空历史无崩溃，给出符合设计的提示。
- [ ] 连续复制/F3 极快操作，记录尚未入库时的实际行为；若产品要求贴实时系统剪贴板而非最新历史，另行明确需求及实现，不擅自改变语义。

### P0-B：截图排除、录屏保护与窗口吸附

- [ ] 录屏保护关闭：将 ClipboardX 面板、设置、弹窗覆盖在测试背景图/应用上；F1 检查截图是否排除自身非贴图窗口以及能否正确显示其后方内容。
- [ ] 未保护贴图在桌面上时再次截图，确认贴图内容可进入截图，并可进行窗口吸附。
- [ ] 录屏保护开启：验证受保护窗口不会泄露内容，受保护贴图不成为自有吸附候选。截图完成/取消/报错后，录屏保护不能被意外解除。
- [ ] 连续 F1、取消、多次截图，检查有无黑块、残影、窗口错误消失、捕获失败或权限设置未恢复。必要时记录 HRESULT（不记录剪贴板明文）。
- [ ] 验证吸附、Tab 候选切换、UIA 控件吸附及读取不支持时的降级。对比截图预览和导出文件。

### P0-C：方向键、原位贴图与焦点

- [ ] 截取醒目的矩形区域按 T，验证贴图初次出现是否在选区原位（注意边框/阴影），无可见跳动或明显白闪。
- [ ] 快速点按、长按四方向键及 Shift 组合键，验证按当前设计微调、每次输入得到处理、不发生 UI 重入 panic/假死/贴图跳跃。
- [ ] 普通拖动、跨屏拖动后立即用方向键微调，验证后续位置与持久化正确。
- [ ] 连续创建多个贴图；鼠标穿透、焦点切换、编辑标注、OCR 选择区或菜单开启时，方向键不误触发窗口移动。
- [ ] 贴图后返回其他应用和截图，检查前台焦点是否符合预期，窗口不应滞留或异常抢焦点。

### P0-D：显隐与生命周期

- [ ] 创建 2–3 张贴图，隐藏全部、恢复全部，重复操作至少 10 次；全部视图和 GPU 内容正常。
- [ ] 隐藏全部后主动新建贴图：按本轮 UX 决策，应恢复全部贴图。确认是否符合用户预期。
- [ ] 隐藏全部后关闭全部，或关闭最后一张再创建新贴图，隐显状态应复位，下一次隐藏/显示正确。
- [ ] 隐显时快速执行创建、关闭、退出、菜单操作，观察异步竞争、空白贴图、注册角色异常、孤儿窗口。原生显隐返回失败时的处理需单独检查。
- [ ] 重启应用后验证贴图持久化/恢复位置。贴图正常关闭后无明显资源泄漏。

### P0-E：复制、保存、贴图失败恢复

- [ ] F1 选择区域，添加文字、箭头、高亮、马赛克等；复制后校对剪贴板和选区图像一致（标注未丢失）。
- [ ] 模拟剪贴板暂时不可写（仅测试环境，可用受控测试工具短时占用，不操作用户敏感剪贴板）：失败应保留选区和所有标注；释放占用后可重新提交。
- [ ] Ctrl+S 弹出保存对话框，验证遮罩不会挡住对话框；点击取消后恢复选区与标注，再次保存成功。
- [ ] 使用测试用不可写路径/无效目标触发保存失败（不要修改系统目录权限）；失败应有提示，选区与标注仍在。修正目录后重试。
- [ ] 若能通过测试注入模拟贴图窗口打开或定位失败，验证无残留贴图且可重新提交。不要为测试把宿主系统修改为不安全状态。
- [ ] 异步编码、复制/保存等待时取消本会话，立即开始新截图；旧任务不得关闭或覆盖新会话。记录剪贴板是否正确保留更新的内容。

### P0-F：多屏 & 混合 DPI（可用时必须测）

- [ ] 单屏 100%、125%、150% 缩放分别验证截图尺寸、位置和文字清晰度。
- [ ] 双屏异构缩放（例如主屏 100%、副屏 150%）；副屏在左边或上方（负坐标）时，检查抓帧、像素选区、原位贴图和跨屏键盘微调。
- [ ] 两屏交换主显示器、旋转其中一屏（有条件），验证窗口坐标、取色、焦点切换和显示器边界。
- [ ] 截图源图导出的像素宽高必须等于所选物理像素范围；比较真实图片与贴图原始位置，而不仅凭肉眼判断预览。

### P1-G：OCR 与其他功能完整性

- [ ] Windows 内置 OCR：中文、英文、多行文本；OCR 行框及选字与实际文字对应。
- [ ] 离线二维码、条码识别；截图 OCR 和贴图 OCR 均可使用。记录系统已安装的 OCR 语言，区分语言包缺失和代码故障。
- [ ] 取色放大镜与 HEX/RGB；标注撤销重做、移动和文字编辑、透明度、滚轮缩放、复制、双击关闭、穿透切换。
- [ ] 延时截图、取消、快捷键冲突及禁用；连续截图/贴图至少 20 次，观察启动延迟、内存和句柄变化（仅记实测，不预设性能已达标）。

### P1-H：macOS 后续独立验证

- [ ] 在有正常桌面权限的 macOS 环境复跑原生 Vision OCR 测试：

```bash
cargo test -p cbx-platform-macos --lib native_vision_ocr_recognizes_multiline_text_without_swift_subprocess -- --nocapture
```

- [ ] 若仍失败，应获取 NSError 原生错误信息并对照最小可复现的 Vision 请求，确认文字识别失败原因，再在 macOS 对应故障域修复；不以删除条码功能或忽略测试作为解决方案。
- [ ] 验证 macOS positioned sticker 契约变更只增加物理坐标参数、不改变既有 macOS 原生展示行为，跨屏和 Retina 场景仍正确。

## 7. 下一轮待办与完成条件

- [ ] 同步完整 V4 工作区至 Windows，并核查基线和差异。
- [ ] Windows 原生 cargo check / Clippy，修复任何仅在 Windows cfg 下出现的编译或 lint 问题。
- [ ] 完成上述 P0 手工测试并保存结果，优先修复截图排除及录屏保护、方向键重入、原位贴图显示。
- [ ] 增加 Windows 原生回归证据（不只依赖 macOS host 编译）。如发现 DWM/GDI 排除不可靠，定位在 Windows `display.rs` 及本包 FFI，不削弱录屏保护、不新引入跨层依赖。
- [ ] 补齐保存真实失败/对话框取消/多屏混合 DPI/显隐失败等回归覆盖，修复重现的新问题，实施红绿验收。
- [ ] 复验 LAN 测试并确认失败根因，达到全仓门禁；继续排查并修复 macOS OCR。
- [ ] 同步正式子系统契约、必要的 LESSONS.md 实战总结；按照一提交一目标组织 commit，Commit Body 记录真实验收命令和范围。未经用户授权不推送、打 Tag 或发 Release。
- [ ] 仅在对应必需平台通过门禁、P0 实机验收通过、已知故障有真实解决或明确经批准的范围决策后，方可宣称 V4 优化完成；未测试的平台或分辨率仍标注未验证。

## 8. Windows 测试回填模板

- 测试日期 / 测试机：
- Windows 版本与 build：
- GPU / 显卡驱动（如相关）：
- 屏幕数量、分辨率、缩放、相对布局：
- Rust 版本 / 分支 / HEAD / 补丁 SHA-256 或提交 SHA：
- 使用的测试数据目录（不含敏感个人路径时）：
- 录屏保护配置、OCR 语言包：
- 门禁输出：fmt / check / clippy / test：
- P0 各编号：PASS / FAIL / NOT RUN：
- 缺陷：编号、最短复现步骤、预期、实际、频率、相关日志与脱敏截图（不含密码、剪贴板真实内容）：
- 回归修复与红绿证据：
- 剩余风险、下一步、验收结论：

## 9. 给下一位执行者的接力指令

先阅读仓库 AGENTS.md 与第 4 节同步说明，确认实际工作区包含 V4 修复；以第 5 节原生编译门禁为起点，再逐项执行第 6 节真机验收。对任何失败做最短复现、定位唯一故障域、补回归测试、红绿验收，最后重新跑全量门禁。不要直接照搬 macOS 原生接口实现，不绕过 Clippy/架构限制，不假定历史记录等同于尚未被捕获的系统剪贴板。把真实 PASS/FAIL/NOT RUN 和新发现写回本交接记录；不要将原机测试通过当作 Windows 实测证据。
