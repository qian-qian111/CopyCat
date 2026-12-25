# 更新日志（CHANGELOG）

每个对外发布版本均对应独立 Git Tag（历史内部测试构建仅留档于本地，不推送至 GitHub Tags）。

---

## [v1.1.0] - 2026-12-25（当前最新）
- **新增（模式 A · 图内原位翻译覆盖层）**：
  - 默认热键 `Alt+T`（`hotkey_translate`）与托盘菜单「译 图内翻译（原位覆盖）」/「✕ 关闭译文覆盖层」，**不污染剪贴板与历史**；
  - 纯 Win32 `UpdateLayeredWindow` 32 位预乘 ARGB 渲染：SDF 抗锯齿圆角不透明软底卡片（浅底深字 / 深底浅字自适应、零重影），右上角深色药丸控制胶囊支持 **`看原文 | 穿透 | 钉住 | ×`**；
  - 绑定触发目标窗口（`WindowFromPoint` + `GA_ROOT`，排除自身 PID）与 `WH_MOUSE_LL` 滚轮计数：未钉住时滚动、切窗、源窗移动/缩放/最小化，或按 `Esc`，均毫秒级自动隐藏；
  - 设置页新增 **`图内翻译热键`** 与 **`翻译专用模型`**（`translate_model`，留空沿用 `ai_model`；`localhost` / `127.0.0.1` 免 API Key）。
- **识别、排版与翻译优化**：
  - `native/mod.rs` 新增 `split_wide_crop_ranges()`：超宽文本行按空白谷底切段识别，避免 2K 全宽摘要被压扁丢字；
  - `blocks.rs` 优化段落合并（`v_gap <= line_h * 0.42`、`left_delta <= line_h * 1.15`）、行高比与元数据/邮箱/URL 拆分（容错 OCR 拼写误差），分离标题、作者、摘要与元数据行；
  - `translate_overlay.rs` 采用双 Pass 渲染 + 垂直重叠中线切分，字号上限按 `0.72 * avg_line_h` 贴合原排版，跳过无汉字或译文未变化的块（作者/机构/DOI 链接原样透出）；
  - `ai.rs` 新增批内去重、ID 字典协议（`{"0": ...}`）、`≤ 7` 条双路并发分片、瞬时失败自动重试、宽松 JSON 修复与嵌套回显自动解包（`extract_translation_str()`），并内置 512 条内存 LRU 缓存。
- **核心修复**：
  - 修复 `hotkey.rs` `WM_HOTKEY` 误读 `lParam` 导致 `Alt+T` / `Alt+W` 串键到复制与 `Alt+Shift+Q` 失效的问题；
  - 修复托盘菜单触发翻译时误绑自身隐藏窗口导致 3 ms 自动隐藏的问题；
  - 修复取消钉住时覆盖原目标窗口句柄及未同步 `initial_fg` 的问题。
- **验证（全部通过）**：`57` 单测（0 警告）+ `20` OCR 回归 + `node --check main.js` + `23/23` E2E + `18/18` 6 组真机实控测试 + `arxiv.org/abs/1706.03762` 实机 `2198px` 全宽验收（`det=15 dropped=0 total=11 unchanged=4 rendered=7 ocr=1258ms api=8252ms`，无重影无重叠无裁字）。
- **校验值**：
  - `CopyCat-Portable.exe`：`aa192d48de01463867e8d1ab3206f8c2f70a51d144332ae093b9250eee90127e`
  - `CopyCat-Setup.exe`：`afdb684ec916e94ee87333439d711eb820dcdc15090d4d1508cefdf536331b06`
  - Payload `CCPAYL2`：`9cd3ae0a4804ada1037b4d616cf3a0a7ee09156eb2f2d5ab3427670dc81c8e59`

---

## [v1.0.1] - 2026-12-24（GitHub Latest）
- **修复**：Edge / Chromium 下 `Alt + 右键` 拖框后鼠标失灵（`WH_KEYBOARD_LL` 同步 `Alt` 状态 + `SWALLOWED_R_DOWN` 严格成对吞掉 `DOWN`/`UP` + 30ms 防抖复位）。
- **修复**：修正 `hook.rs` 与 `rawinput.rs` 中写错的 `VK_LMENU` / `VK_RMENU` 键码（`0xA2 / 0xA3` → `0xA4 / 0xA5`），不再误伤 `Ctrl + 右键`。
- **修复**：UIA 网页提取优化
  - 超链接跳过 `ValuePattern`，显示 `Releases` 而非 raw URL；
  - 过滤 `Permalink:` / `Link to ` 隐藏锚点图标标签；
  - 保留 `ListItem.Name` 并按 `◦` / `▪` 自动拆回嵌套子项换行；
  - 修复 2 行折行文本外接框包住短加粗词（如 `提示`）时被误删的 Bug，并放宽叶子文本选区比例至 `0.45`。
- **验证**：44 项单元测试通过，0 警告；Edge GitHub 页面实测通过。
- **校验值**：
  - `CopyCat-Portable.exe`：`a513c0fd3747d166806f283ea30c45989c9dbb42f3825835c96e4f8ea2ca71f9`
  - `CopyCat-Setup.exe`：`9dcc87f13e88d6ed5b1bda674d4ce012fa242905c19d53396adec6c64a02d253`
  - Payload `CCPAYL2`：`0ede44b01efb60095d56d44e583e63f0a7d7b27963f42c2198410fac2727524b`

---

## [v1.0.0] - 2026-12-24（GitHub 首个正式版）
- **首发**：原生 Rust + ONNX Runtime（零 Python 依赖）+ PP-OCRv5 mobile（18,383 字符字典）+ Win11 Fluent 极简工作台（浅色 / 深色 / 跟随系统）+ 单文件 `CCPAYL2` 自解压便携版与安装版。
- **基准**：20 用例分层难度评测（`--release`）平均 CER `2.91%`，总耗时 `2312 ms`。
- **校验值**：
  - `CopyCat-Portable.exe`：`e6adfbc72ef30021118932269cc9fd4c822fb66d6fbd0e45211dc5d09df08be0`
  - `CopyCat-Setup.exe`：`78bbbc94d20572a36c4e56f7d394ec0ab96e7fecc89d1520b82a4033b91e82e2`
  - Payload `CCPAYL2`：`0fa4f222245f93bd5d06551e79f85403b2f4c5b7160657aad8414120d53de9bd`
