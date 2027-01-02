# 更新日志（CHANGELOG）

每个对外发布版本均对应独立 Git Tag（历史内部测试构建仅留档于本地，不推送至 GitHub Tags）。

---

## [v1.3.8] - 2027-01-02（GitHub Latest）
- **避免纯英/中/日截图误冷加载韩文 ONNX 模型（消除 ~500 ms 尖峰）**（`ocr/native/mod.rs`）：
  - 基于本机真实日志定位：英文推文截图因单个微小图标/噪点框（`det=11 dropped=1`）触发 `korean_PP-OCRv5_mobile_rec.onnx` 冷加载，导致 `ocr` 从 `326 ms` 暴涨至 `800 ms`。
  - 新增纯函数 `should_queue_kr_retry()` 并在逐行重试前过滤：
    - 剔除微小图标/圆点/细竖线框（`min_dim < 10px` / `max_dim < 18px` / `area < 200`）；
    - 跳过置信度尚可的干净纯 ASCII 英文/数字词（`conf >= 0.72` 且 `alnum >= 3`）及清楚的日文假名行（`conf >= 0.75`）；
    - 仍保留 `>= 18×18` 单字韩文气泡、低置信误读及混排图里的韩文行 100% 召回。
  - 新增对应单元测试 `korean_retry_gate_skips_tiny_icons_and_clean_ascii_or_kana`。
- **2K/4K 无 UIA 文档视口场景下的抓带高度上限与采样同步优化**（`ui/translate_overlay.rs` / `capture/mod.rs`）：
  - 当 `doc_guard` 不可用且视口高度 `> 1024 px` 时也启用 `PIN_BAND_MAX_H = 960` 上限（削减 2K/4K `BitBlt` 读回 33%–56%）；
  - 将 `y_step = 2` 阈值由 `ch > 1200` 收紧至 `ch > 840`，避免裁剪后的 `960 px` 条带退回 `y_step = 1` 导致行数翻倍、抵消读取优化收益。
- **测试脚本稳健性修复**（未进入发布二进制）：修复 `mock_refusal_e2e.py` 的 `GetCursorPos`/`ScreenToClient` `ctypes` 签名与光标到位等待，消除拖拽竞态抖动，复跑一次即 **`8/8`** 全绿。
- **版本与验证（全部通过 · 0 警告）**：
  - 同步 `copycat/Cargo.toml`、`launcher/Cargo.toml`、3 个 `.rc` 文件及双方 `Cargo.lock` 至 **`1.3.8`**。
  - `copycat` **`83/83`** + `launcher`/`installer` **`4+4`**（双仓 `--locked` 通过）+ CI 一致性校验 + `node --check main.js` + `deps-manifest.json` `7/7` + 3 个 EXE PE `VERSIONINFO=1.3.8` 核验。
  - 双基准 OCR 逐位回归对照：`gradient_eval` **`20/20`（0 差异，`2564 → 2440 ms`）**、`jp_manga_eval` **`8/8`（0 差异，`missed=[]`）**。
  - `180 Hz` 端到端实测：`sticky_pin_e2e.py` **`9/9`**（`fps=151.6`、`avg_match=0.13ms`）、真实 Edge `uia_edge_e2e.py` `8/9`（`fps=136.1`、`avg_match=0.32ms`、`ocr=280ms`、`drift=(0,0)`、`drift_bot=0`；未过项为访客版 Edge 懒加载无障碍 `doc_url=false`）、`e2e_test.py` **`23/23`**、`mock_refusal_e2e.py` **`8/8`**。
- **校验值**：
  - `CopyCat-Portable.exe`：`b8da20fb30587fd7500f41c6b0030d3db0b9aec71a5241bf732e0dff38082e97`（`37.25 MiB`）
  - `CopyCat-Setup.exe`：`930aa20d4956dde952bfc0d9c43fe86ca5e33e9d47be1d4c4247f512804274d4`（`37.29 MiB`）
  - Payload `CCPAYL2`：`04e307a87629ac5fe306d6a076a8481ce729d8e6209ed2858ea93df0b4e301ae`

---

## [v1.3.7] - 2027-01-02（GitHub 历史）
- **无损算法优化（零精度回归）**：
  - **「钉住」滚动匹配核心大幅提速**（`ui/translate_overlay.rs`）：
    - 单帧仅扫描一次 `mask` 判断 `all_unmasked` 并外提 `has_rgb` 分支，为典型无遮挡窄条带提供无分支连续切片循环；
    - `ncc_for_shift` 升级为**整数 `u64` 单遍协方差/方差恒等式**（`u8` 平方和远小于 `u64` 上限，无浮点舍入漂移）；
    - `rgb_sad_for_shift` 特化无遮挡 RGB `col_stride=1 / >=2` 内层循环并使用 `u32` 行累加器。
    - 独立微基准（`64×450` 条带）：`NCC` `119.97 µs → 13.36 µs`（**`8.98×`**，`diff=0.00e0`），全范围 `RGB SAD` 粗搜（247 shifts）`2.503 ms → 1.394 ms`（**`1.80×`**，`diff=0.00e0`）；**真实 Edge 端到端实测 `avg_match` `0.74 ms → 0.30 ms`（`-59.5%`）**。
  - **PP-OCRv5 前后处理与解码优化**（`ocr/native/{rec,det,mod}.rs`）：
    - `ctc_decode_stats` 增加 Softmax 概率 `> 0.5 && <= 1.0` 早退（`vocab=18,385` 上跳过 ~80–95% 扫描，独立微基准 `120×18385` `2.987 ms → 0.090 ms`，**`33.27×`**，逐位一致）；
    - `detect_boxes` 与 `run_pass` 预计算 `[f32; 256]` 归一化 LUT（消除逐像素 `f32` 除法，并外提到 bucket 循环外）。
  - **`StripCapture` 降采样优化**（`capture/mod.rs`）：预计算列区间栈 LUT（`strip_w <= 128`）、行级 `row_has_excl` 跳过无遮挡行判断、固定点亮度 `(ab*117 + ag*601 + ar*306) >> 10`（`±0.5 LSB`，零除法）。
  - **建块与占位符还原优化**（`ocr/blocks.rs`）：`restore_tokens` 改用无正则 `replace_spaced_token()`（并校验纯 ASCII 数字，消除循环内重复编译 `Regex`）；`sample_ring_median_bg` 改用 O(n) `select_nth_unstable(m)` 替代 3 次完整排序（独立微基准 600 字节 `6.28 µs → 1.98 µs`，**`3.17×`**）。
- **遥测统计修复**（`ui/translate_overlay.rs`）：切到其他应用进入 `bg_occluded` 时刷新/重置 `burst_start`、`burst_frames` 及速度前馈状态，修复长期挂起后恢复时 `pin scroll perf` 统计出 `fps=2.5` 的失真问题。
- **诚实说明**：OCR 端到端总耗时 ~99% 由 ONNX Runtime 神经网络推理主导（`gradient_eval` `2564 → 2535 ms`，`jp_manga_eval` `1161 → 1209 ms`，属单次运行正常波动），因此本版主要体感收益落在**「钉住」滚动匹配 CPU 开销降低近六成**与更干净的运行态稳定性。
- **版本与验证（全部通过 · 0 警告）**：
  - 同步 `copycat/Cargo.toml`、`launcher/Cargo.toml`、3 个 `.rc` 文件及双方 `Cargo.lock` 至 **`1.3.7`**。
  - `copycat` **`82/82`** + `launcher`/`installer` **`4+4`**（双仓 `--locked` 通过）+ CI 一致性校验 + `node --check main.js` + `deps-manifest.json` `7/7` + 3 个 EXE PE `VERSIONINFO=1.3.7` 核验。
  - 双基准 OCR 逐位回归对照：`gradient_eval` **`20/20`（0 差异）**、`jp_manga_eval` **`8/8`（0 差异）**。
  - `180 Hz` 最终包端到端实测：`sticky_pin_e2e.py` **`9/9`**（`fps=150.9`、`avg_match=0.12ms`）、真实 Edge `uia_edge_e2e.py` `8/9`（`fps=140.9`、`avg_match=0.30ms`、`drift=(0,0)`、`drift_bot=0`；未过项为访客版 Edge 懒加载无障碍 `doc_url=false`）、`e2e_test.py` **`23/23`**；`mock_refusal_e2e.py` 两轮覆盖 **`8/8`** 全项（单轮出现 1 次拖拽起点未就绪零尺寸抖动，且本版未改动拒译逻辑）。
- **校验值**：
  - `CopyCat-Portable.exe`：`91a62c24e3f48c8abd2055c3bebc143b1979365a920ada515fdf2d3299215949`（`37.25 MiB`）
  - `CopyCat-Setup.exe`：`19fcf64117efd694074fd2a5750c86627bcefb2c47ae6e583db328ddb951a0c2`（`37.29 MiB`）
  - Payload `CCPAYL2`：`9cd4222bbb606c9294476b1b2a4ed76245da6c5666cf141a03ec63796348c134`

---

## [v1.3.6] - 2027-01-01（GitHub 历史）
- **精简控制胶囊为 4 键**：移除低实用性的「穿透」按钮，胶囊调整为 `看原文 | 钉住 | 字号 | ×`（`256dp`），切分更宽松清晰。
- **重做「钉住」便利贴跟随引擎（`strip+guard` 高帧率架构）**（`capture/mod.rs` / `ocr/uia.rs` / `ui/translate_overlay.rs`）：
  - **自动直穿滚轮 + 跨应用临时隐藏**：进入「钉住」自动启用 `WS_EX_TRANSPARENT`（鼠标在卡片上也能顺滑上下滚），并绑定源窗口 `source_hwnd`——切去其他应用或最小化时临时隐藏，切回自动恢复原位；Smart Lock 在钉住态下暂停自动重译防自截。
  - **为什么不让 UIA 驱动实时动画**：实测 Edge/Chromium 的 `UIA BoundingRectangle()` 仅在主线程布局提交时按段跳变（约 15–30 Hz，有明显“瞬移感”），且滑出个别锚点易误报 `anchor gone`；因此实时运动统一改由 **GPU 合成像素窄条带**驱动，UIA 退居幕后作为 **`DocGuard`**（每 `180ms` 校验视口矩形与 URL 切页秒隐藏）与**停稳 ≥ 1s 后的 `ScrollAnchor` 零漂移静默微校**。
  - **140–194 FPS 高帧率优化**：
    - `StripCapture` 复用持久化 `CreateDIBSection` 映射指针 + 纯 `SRCCOPY`（去掉 `CAPTUREBLT`，零每帧 GDI 创建/销毁与 `GetDIBits` 拷贝），并支持按 `DocGuard` 顶边做 `192 × ≤960 px` 垂直子带读回（砍半读回开销）；
    - RAII `TimerResGuard`（`timeBeginPeriod(1)`）+ 取消活跃滚动期多余 `sleep` + 按 `display_refresh_hz()` 自适应 `120–240 Hz` VSync 节奏；空闲期每 `6ms` 仅读原子 `wheel_seq`（近 `0%` CPU）；
    - 未改变裁切边缘的纯纵向平移改走**位置专用 `UpdateLayeredWindow`**（跳过位图与尺寸重传）+ 去掉冗余 `SetWindowPos` + `MOVE_PENDING` 消息合并；
    - `ScrollScratch` 零堆分配匹配：先比相邻帧（静止尾巴帧 `0.02ms` 秒退）+ `±72px` 局部快搜 + O(1) `reconcile_anchor_local`（`next_dy ± 14px` 微校，消除 `3–4ms` 全搜索尖峰）+ 防周期色块误跳护栏。
  - **减轻滑动漏原文 & 胶囊体验细节**：
    - 连续同向平滑滚动 ≥ 2 帧启用保守 `0.55×` 延迟前馈（限幅 `±12px`，停稳/歧义帧立刻归零）；
    - 卡片防漏边外扩由 `1dp` 调整为 **`4dp × 2dp`**；
    - 钉住后顶边滑入工具栏时胶囊稳停在 `vp_top + 6`（不再跳进正文中央挡字或吞滚轮），并为胶囊补充 `WM_MOUSEWHEEL` 转发；
    - 取消钉住折叠 `scroll_dy` 时同步平移 `blocks` 坐标，避免后续切字号/看原文偏移。
- **已知边界说明**：纯桌面跨进程 `BitBlt` 在猛甩滚轮瞬间物理上仍可能有几毫秒微差；默认状态 Edge 若处于懒加载无障碍模式（`doc_url=false`），切页隐藏由 `PageChanged×2` 兜底。
- **版本与验证（全部通过 · 0 警告）**：
  - 同步 `copycat/Cargo.toml`、`launcher/Cargo.toml`、3 个 `.rc` 文件及双方 `Cargo.lock` 至 **`1.3.6`**。
  - `copycat` **`82/82`** + `launcher`/`installer` **`4+4`**（双仓 `--locked` 通过）+ CI 一致性校验 + `node --check main.js` + `deps-manifest.json` `7/7` + 3 个 EXE PE `VERSIONINFO=1.3.6` 核验。
  - 上一轮 `180 Hz` 实测（改动与发版包代码一致）：`sticky_pin_e2e.py` **`9/9`**（`fps=150.0`、`avg_cap=5.52ms`、`avg_match=0.14ms`）、真实 Edge `uia_edge_e2e.py` `8/9`（`fps=140.2`、`avg_cap=5.37ms`、`avg_match=0.70ms`、`drift=(0,0)`、`drift_bot=0`）、`e2e_test.py` **`23/23`**。
- **校验值**：
  - `CopyCat-Portable.exe`：`f443d49a6351853879fca1e92b269b2e7b16eac8fd9dbdcf4fd7639af765b3f4`（`37.25 MiB`）
  - `CopyCat-Setup.exe`：`3d3557e6684f001844b77117ceaf2b4eb1b7a8e69efaad8e36a144e6504453cb`（`37.29 MiB`）
  - Payload `CCPAYL2`：`5895b0ff1805616bb01fd5f49937ad78d7f1261f825a3974de3a24769a8a97c1`

---

## [v1.3.5] - 2026-12-30（GitHub 历史）
- **混语种单图与单行韩文逐行重试**（`ocr/native/mod.rs`）：
  - `auto` 模式由原先“整图丢弃率过半才切换韩文模型”升级为**逐行候选重试**：仅对丢弃 / 空白 / 低置信度（`< 0.85`）的候选行复用 `crops` 单独调用韩文 `PP-OCRv5` 识别，并移除 `total_boxes >= 2` 限制以支持单行韩文截图。
  - `should_replace_line_with_korean()` 要求明确的 Hangul 音节证据与置信度余量（保留行需 `>= 2` 音节且 `+0.08`，含假名行需 `+0.12`），避免误劫持中/英/日/公式行，也不破坏同一张图里原本准确的中/英/日识别结果。
  - 新增可复用 `#[ignore]` 评测 `jp_manga_eval_pipeline`。
- **全批审核拒译预算与熔断**（`ocr/ai.rs`）：
  - `fetch_chunk_isolating_refusals()` 新增单批额外请求预算上限 `MAX_BISECT_REQUESTS = 10` 与连续单条拒译熔断阈值 `MAX_CONSEC_LEAF_REFUSALS = 4`，遇 `HTTP 429` 立即熔断停止轰炸。
  - 熔断后未继续探测的分片保持 `omitted_count`（不虚报 `refused_count`）；整批零成功且已触发熔断时仍返回 `"内容被上游 AI 审核拦截拒译"`。
  - 抽取纯函数 `isolate_refusals_with()` 并新增 4 组确定性单元测试（1 坏、2 分散坏、全 8 坏、429 熔断）。
- **日漫振假名（furigana）去重过滤**（`ocr/blocks.rs`）：
  - 仅在图内翻译建块阶段（`build_blocks()`，不影响剪贴板取字）过滤紧贴汉字主行上方（横排）或右侧（竖排）、纯假名且显著更小的注音框（兼容 DBNet unclip 膨胀），消除日漫翻译中的重复小气泡。
- **版本与验证（全部通过 · 0 警告）**：
  - 同步 `copycat/Cargo.toml`、`launcher/Cargo.toml`、3 个 `.rc` 文件及双方 `Cargo.lock` 至 **`1.3.5`**。
  - `copycat` **`81/81`** + `launcher`/`installer` **`4+4`** + CI 一致性校验 + `deps-manifest.json` `7/7` + **`20/20` OCR 回归（`--release`，`2.89s`，全部 `drop=0`）** + **8 组日漫/混排/单行韩文 + `src_romance_manga.png`（全命中，振假名 `7/7` 剔除剩 `2` 块，混排图 `6/6` `drop=0`）** + **`24/24` E2E** + **`8/8` Mock 拒识/拒译**（冷缓存全 8 拒译请求数 **`15 → 8`**）+ 3 个 EXE PE `VERSIONINFO=1.3.5` 核验。
- **校验值**：
  - `CopyCat-Portable.exe`：`03d83fcbf45509234bac9748729fe7a803ceecda6ccf2557ba4eb1fd0f75773a`（`37.21 MiB`）
  - `CopyCat-Setup.exe`：`abe50284fb185cb41ee0b4fd14a9d84000df424eae3897b48ae52b65a5187de0`（`37.25 MiB`）
  - Payload `CCPAYL2`：`8ab022ec53c6e598896c97e29d7a01e132665cb87131d0560da9e70508cbd769`

---

## [v1.3.4] - 2026-12-29（修订版 · GitHub 历史）
- **新增：内置「检查更新」功能**（`core/update.rs` / `core/config.rs` / `ui/tray.rs` / `app.rs` / `ui/settings.rs` / `ui/ipc.rs` / `ui/assets/main.{html,js}`）：
  - **双入口一键检查**：托盘右键新增 `↻ 检查更新`；设置页底部新增「版本与更新」卡片（动态显示当前版本号、`检查更新`、`打开 Releases` / `前往下载 vX.Y.Z`、纯文本更新摘要）。
  - **可选启动静默检查**：新增 `auto_check_update`（默认 `false`，保持纯离线启动；开启后仅在发现新版时轻提示）。
  - **双通道防限流**：优先调用 GitHub Releases REST API 获取完整摘要；遇共享代理 IP `403 / 429` 限流时自动切换 `releases/latest` 的 `302` 跳转通道解析 `Location` 最新 Tag（零 API 限流）。
  - **安全原则**：严格校验官方 HTTPS 白名单 `https://github.com/qian-qian111/CopyCat/releases`，仅由系统默认浏览器打开官方下载页，不静默下载执行未签名二进制；WebView2 CSP 保持 `connect-src 'none'`。
- **修订版修复（9 项审阅核实项）**：
  - `ui/translate_overlay.rs` / `pipeline.rs`：真实统计 `fitted.len() + tilted_rendered` 与 `overflow_skipped`；全部块因过长溢出时立即隐藏空层避免留空胶囊，并在非自动模式下提示调小字号；合并为单一 `show(..., is_auto)`。
  - `ocr/native/mod.rs`：`split_wide_crop_ranges()` 删除空 `if score == 0 {}` 分支，同分空白谷底按距 `target` 最近选择（避免偏左硬切）。
  - `ocr/ai.rs`：`is_retryable_error()` 收紧为白名单（仅重试 `408/409/425/429/5xx` 与 `翻译请求失败:` / `读取响应失败:`），确定性 JSON 解析错误快速失败；`is_content_filter_error()` 移除宽泛裸词（`safety` / `moderation` / `敏感内容` / `返回 451`），仅匹配结构化错误码与明确短语。
  - `ocr/uia.rs`：`GetText(4096)` 截断判定改为按 UTF-16 码元 `encode_utf16().count() < 4096`。
  - `pipeline.rs` / `ui/translate_overlay.rs`：自动翻译路径的 `paddle` / `winocr` 错误提示补充 `if !is_auto` 守卫；新增 `defer_auto_retranslate()` 防止 `OCR_BUSY` 时丢弃滚停自动重译。
  - `core/update.rs` / `app.rs` / `ui/settings.rs`：升级为完整 **SemVer 2.0.0** 预发布排序（`1.4.0 > 1.4.0-rc.1 > 1.4.0-beta.10 > 1.4.0-beta.2`）；新增共享 `try_begin_check()` 防并发锁避免连点托盘/设置页弹出多个请求与对话框。
- **文档与版本同步**：同步 `README.md`、`copycat/dist/使用说明.md`、`copycat/Cargo.toml`、`launcher/Cargo.toml`、3 个 `.rc` 文件及双方 `Cargo.lock` 至 **`1.3.4`**。
- **验证（全部通过 · 0 警告）**：`copycat` **`78/78`** + `launcher`/`installer` **`4+4`**（双仓 `--locked` 通过）+ CI 一致性校验 + `deps-manifest.json` 7/7 + **`20/20` OCR 回归（`--release`，`2.41s`，全部 `drop=0`）** + **`24/24` E2E** + **`8/8` Mock 拒识/拒译**（`omitted=0 refused=2 rendered=6`）+ PE `VERSIONINFO=1.3.4` 核验。
- **校验值**：
  - `CopyCat-Portable.exe`：`d634a6195f2447eca334026bfdfea35a6c07e67566f235fee59ab0689345aa64`（`37.20 MiB`）
  - `CopyCat-Setup.exe`：`6b1b6fc3de4d51ebc16eeca0628f151ba37d8a65ba43598af30a9c502f5ae2ce`（`37.24 MiB`）
  - Payload `CCPAYL2`：`7a8cca4d910ef50d588075556d6b500063f8d8066f53ecd637d4b65c27d3a945`

---

## [v1.3.3] - 2026-12-28（修订版 · GitHub 历史）
- **隐私与稳定性修复**：
  - **诊断包完整脱敏**（`core/diag.rs` / `core/log.rs`）：
    - `redact_text_log()` 除原有的 `uia:` / `raw:` / `paddle:` / `ai:` 外，新增脱敏 `translate sample:`、`som[i] src=... -> zh=...`（兼容无时间戳行，避免 `som[i]` 中 `]` 误切前缀）、`translate refusal text skipped` 及 `ai failed: AI 拒识:` 后的模型输出片段，仅保留字数与定位信息；
    - `log::log()` 强制转义 `\r` / `\n` 为单行写入，防止多行文本把续行甩出前缀标签；`redact_text_log()` 同时用时间戳判定兜底遮蔽旧版日志中已落盘的无时间戳续行；
    - 同步更新诊断包 `system.txt` 中的 `log_text_redacted` 说明。
  - **修复超长中文历史导入崩溃**（`core/history.rs`）：将 `it.text.truncate(200_000)` 替换为按 UTF-8 `is_char_boundary()` 回退的安全截断函数 `truncate_utf8_bytes()`，彻底消除多字节汉字（`200_000 % 3 == 2`）与 Emoji 跨边界导入时的 `panic`。
  - **修复二分拒译统计偏差**（`ocr/ai.rs`）：`fetch_chunk_isolating_refusals()` 改为逐项返回 `refused_flags`，确保 `1301` / `content_filter` 二分隔离条目准确计入 `refused_count` 而非 `omitted_count`，且二分期间的非审核网络/5xx 错误不再误报为拒译。
- **修订版补充（发布可信度 / CI / 安全收紧 / 文档对齐）**：
  - **版本号统一为 `1.3.3`**：同步 `copycat/Cargo.toml`、`launcher/Cargo.toml`、`copycat/res/app.rc`、`launcher/res/{launcher,installer}.rc`（PE `FileVersion` / `ProductVersion` 实测 `1.3.3`），`launcher/src/installer.rs` 改用 `env!("CARGO_PKG_VERSION")`；更新双方 `Cargo.lock`。
  - **CI 与可复现依赖校验**：新增 `.github/workflows/ci.yml`（Windows CI：版本一致性、`node --check`、`deps-manifest.json` 校验、双 crate `cargo test --locked`）与 `copycat/deps-manifest.json`（固定 7 项外部模型/DLL 大小、版本、来源及 SHA-256）；`package.py` 打包前强校验并生成独立 `SHA256SUMS.txt` 发布附件。
  - **安全收紧（保留开源局域网自部署多样性）**：
    - `settings.rs` / `ipc.rs` / `main.{html,js}`：**API Key 只写不读**，绝不下发明文 Key 到 WebView JS（仅返回 `ai_api_key_set`，留空保存保持原 Key、点「清除」才删除；拉取模型/测试连接仅在同源时复用已存 Key）；
    - `webview.rs` / `main.html`：启用严格 **CSP**（`default-src 'none'; connect-src 'none'; ...`）+ `NavigationStarting` 导航隔离（仅允许 `about:blank` / `data:text/html`）+ 拦截新窗口弹窗与禁用内置错误页；
    - `config.rs` / `ai.rs`：非本机地址默认禁止明文 `http://`（仅 `https://` 与 `localhost` / `127.0.0.1` / `::1` 免确认，同时修复 `[::1]` IPv6 回环解析）；设置页新增**「允许非本机明文 HTTP」**显式开关（默认关闭），兼顾安全与局域网 Ollama 等自建服务多样性。
  - **文档同步**：重写 `README.md` 与随包 `copycat/dist/使用说明.md`（修正“默认 Windows OCR”过时描述，补齐 `Alt+T`、自动翻译、韩文模型、字号、双提示词与安全说明；以后 `README.md` 按大/次版本集中更新）。
- **包含 `v1.3.2`（未单独发版）全部改进**：
  - 设置页可编辑 `ocr_prompt.txt` / `translate_prompt.txt`（支持 `{target}`、`{max_idx}`）与一键「重置原始提示词」；
  - AI 识图 `recognize()` 复用共享连接池、拦截 `content_filter` / 礼貌拒识，且 `hybrid` 模式下失败/拒识自动回退本地 `PP-OCRv5` 结果（绝不写入拒识话术到剪贴板）。
- **验证（全部通过 · 0 警告）**：`copycat` **`72/72`** + `launcher`/`installer` **`4+4`**（含 `--locked` 校验）+ 版本一致性检查 + `node --check main.js` + `deps-manifest.json` 7/7 校验 + **`20/20` 分层 OCR 回归（`--release`，`2.69s`，全部 `drop=0`）** + **`24/24` E2E** + **`8/8` Mock 拒识/拒译端到端测试**（`omitted=0 refused=2 rendered=6`）+ 3 个 EXE PE `VERSIONINFO=1.3.3` 实测。
- **校验值**：
  - `CopyCat-Portable.exe`：`1478df8b52a15146b248f9b71064c403acec976acc1d41eef2c6f827be37a682`（`37.18 MiB`）
  - `CopyCat-Setup.exe`：`bd819c5a4f60ae0d8a2fb791d661525bfee2a1d06f6b2e10e59e8455d464623e`（`37.23 MiB`）
  - Payload `CCPAYL2`：`a24253f9e892e39c271d3c48d09acfbe2402ae574c57719642f24f14de883270`

---

## [v1.3.2] - 2026-12-28（本地留档 · 已并入 v1.3.3 发布）
- **新增 / 修复**：
  - **可编辑双提示词 + 一键重置**（`core/config.rs` / `ocr/ai.rs` / `ui/settings.rs` / `ui/assets/main.{html,js}`）：
    - 数据目录新增 `ocr_prompt.txt` 与 `translate_prompt.txt`（支持多行编辑，留空或等同默认时自动使用内置版本）；
    - 设置页新增「AI 识图提示词」与「图内翻译提示词」（支持 `{target}`、`{max_idx}` 占位符）编辑框，各配**「重置原始提示词」**按键；内置默认文案改为客观中立的逐字转录/忠实直译指令，帮助减少良性文献/漫画误拒（**不承诺也无法绕过**上游平台级内容审核）。
  - **AI 识图拒识防护与本地回退**（`ocr/ai.rs` / `pipeline.rs`）：
    - `recognize()` 复用共享 `http_agent()` TLS 连接池，检测 `finish_reason: "content_filter"` 及 `is_ocr_refusal_response()` 礼貌拒识话术，绝不把「抱歉，我无法识别」写入剪贴板；
    - `hybrid` 混合模式下若 AI 识图失败或拒识且本地 `PP-OCRv5` 已有结果，自动无缝回退至本地识别文本并如实提示。
- **验证（全部通过 · 0 警告）**：`copycat` **`69/69`** + `node --check main.js` + **`24/24` E2E** + 易误拒样本实测（轻度恋爱漫画英/日/韩 + 医学/性健康科普术语）：
  - **本地 OCR（`PP-OCRv5`）**：医学 `7/7` 行 `q=0.99`（`528ms`），恋爱英/日全准确（`226ms`），零拒识；
  - **AI 识图（`glm-4v-flash`）**：医学 `100%` 原样转录（`1.49s`），恋爱英/日全准确（韩文气泡仍见 `glm-4v-flash` 固有幻觉）；
  - **AI 图内翻译（`glm-4v-flash`）**：医学 `2/2` 全译（`refused=0, 1.71s`），恋爱英/日全译（`refused=0, 2.11s`）。
- **校验值**：
  - `CopyCat-Portable.exe`：`a39b66c001db949d9a4e1285c580f873fbea97145ac2eead8b431c0d7a5aba26`（`37.19 MiB`）
  - `CopyCat-Setup.exe`：`b9071ef84d01fafb707064b631553872692f81f722f1762d43018f7af02f1661`（`37.23 MiB`）
  - Payload `CCPAYL2`：`232c7974a865f90c0b82b1c6a6e6424b495e5a8ed448626b2b62f0cefcd77a65`

---

## [v1.3.1] - 2026-12-28（GitHub 历史）
- **核心升级**：
  - **韩文 + 日文全本地 OCR**（`ocr/native/mod.rs` / `core/config.rs` / `package.py`）：
    - 随包集成 `korean_PP-OCRv5_mobile_rec.onnx`（`12.78 MiB`）+ `ppocrv5_korean_dict.txt`（完整覆盖 **11,172** 个现代韩文音节），与内置中/英/日模型共享同一 `det` 会话并按需懒加载（日常零额外启动耗时）；
    - 新增 `ocr_rec_lang`（`auto` 默认 / `zh_jp` / `kr`）：`auto` 模式下中/英/日识别高丢弃率时零重复检测复用 crops 自动切韩文识别重试；实测韩漫 `kr_manhwa` 识别由 `3→8` 行（`hangul=51, drop=0`，`451ms`），**彻底消除 `glm-4v-flash` 编造台词幻觉**；
    - 实测核验内置 18,383 字库已完整覆盖日文平/片假名与新字体常用汉字（探针零缺失）。
  - **速度优化（#5）**（`ocr/ai.rs`）：
    - 复用全局 `ureq::Agent` HTTP/TLS 连接池（免除分片与滚停重复握手）；
    - 分片升至 `CHUNK_SIZE=8`、`MAX_WORKERS=3`；LRU 内存缓存扩至 `1024` 条；
    - 实测双栏论文 `paper_2col` API 耗时由 `5.38s → 3.70s`（**-31%**）。
  - **低成本术语表 + 滚动短上下文注入**（`core/config.rs` / `ocr/ai.rs` / `pipeline.rs` / `ui/settings.rs`）：
    - 新增 `context_inject`（默认开启）与 `glossary.txt`（设置页可直接编辑，每行 `原文=译文` 或保留词，最多 40 条）；
    - 仅在连续阅读时注入 `≤160` 字最近译文短摘要（5 分钟空闲或 `Esc`/撤防/新手动框选即清空），每批仅多约 `+120~180 Token`；`cache_key` 纳入术语表哈希防脏缓存。
  - **倾斜文字旋转渲染防叠字（#4）**（`ocr/types.rs` / `ocr/blocks.rs` / `ocr/native/mod.rs` / `ui/translate_overlay.rs`）：
    - 透传 `LineRot` 几何参数，倾角 `≥ 5°` 的行独立绘制水平本地圆角卡片并用双线性逆仿射旋转合成，彻底修复 `-9°` 旋转模糊图叠字问题。
  - **整页均衡字号系统 + 胶囊实时切换**（`ui/translate_overlay.rs` / `ui/assets/main.{html,js}`）：
    - 新增 `overlay_font_size`：`auto`（两阶段 **60% 上中位数** 整页均衡，参照 `BallonsTranslator`）、`auto-2`/`auto+2` 相对微调及 `11 / 14 / 16 / 19 / 22px` 自选型号（局部窄框仍自动微缩防截断，绝不打 `...`）；
    - 控制胶囊升级为 5 键（`看原文 | 穿透 | 钉住 | 字号 | ×`），点第 4 键实时循环切换并**零 API 重绘**。
- **未添加离线翻译模型**；未启用重型气泡轮廓检测（#1）。
- **验证（全部通过 · 0 警告）**：`copycat` **`69/69`** + `launcher`/`installer` **`4+4`** + `node --check main.js` + **`20/20` OCR 回归（`2.79s drop=0`）** + **`24/24` E2E**（含胶囊字号实时切换）+ 5 场景实机验收（韩漫零幻觉 6/6、`-9°` 旋转模糊图零叠字 5/5、日漫 6/6、双栏论文字号四档切换、11px 术语表锁定 `深度Transformer`/`CopyCat`）。
  - **无损算法优化 & AI 拒译隔离**（`ocr/native/img.rs` / `ui/translate_overlay.rs` / `ocr/ai.rs` / `pipeline.rs`）：
    - `bgra_to_rgb` 预分配切片写入、`resize_rgb_box`/`resize_rgb_bilinear` 预计算 `x` 查找表、`crop_rotated_rgb` 行增量仿射步进（数学等价、零精度损失）；
    - `measure_fit_font` 由线性递减改为**精确二分查找**（最多 `~5` 次测量，消除经验公式低估）并在整批渲染内**共享单个测量 `HDC`**（降低 GDI 句柄开销）；
    - 新增 `is_content_filter_error()`（识别智谱 `1301`、`content_filter`、`data_inspection_failed`、HTTP `451`、`finish_reason: "content_filter"`）+ 递归二分隔离（1 句敏感不再拖垮同批 7 句），以及 `is_refusal_response()` 防把「抱歉，我无法翻译」贴到气泡上并诚实提示 `refused_count`。
- **校验值**：
  - `CopyCat-Portable.exe`：`1c3030c5c89e1c45632d95c6de28b899fa37ea22a9b0f9848954e69c13486326`（`37.17 MiB`）
  - `CopyCat-Setup.exe`：`21a2e47f31051b9ef8c29f728ac200b7db6a26612d436e2874b1fb7cf768fb59`（`37.22 MiB`）
  - Payload `CCPAYL2`：`e2d67fbba2f6c32bfbfe1ba1960063cbe7734d92b0120129409d27bd9eec11e4`

---

## [v1.3.0] - 2026-12-28（GitHub 历史）
- **新增 / 优化**：
  - **日漫竖排气泡与多语种直译**（`ocr/types.rs` / `ocr/native/mod.rs` / `ocr/blocks.rs`）：
    - `RawOcrOutput` 透传 DBNet 原始检测框 `det_boxes`；
    - `blocks.rs` 新增 `has_kana()`、`has_hangul()`、`is_heading_line()`、`is_vertical_line()` 与 `build_blocks_from_det_boxes()`；
    - 竖排漫画列按日漫规范**从右向左（RTL）**聚合成气泡并按列宽估算字号，横排正文行距阈值适度放宽至 `0.68 * line_h`，`target="zh"` 允许假名与韩文直通翻译。
  - **双栏学术论文 + 通栏图表 XY-Cut 拆分**（`ocr/native/det.rs`）：
    - 新增 `split_horizontal_band()` 水平空白带回退切分（并将递归深度上限由 `3` 调至 `4`），避免通栏 `Figure` 框阻断垂直列沟槽导致双栏行交错；实测 `paper_2col` 由 `29` 碎片行收敛至 `15` 个完整段落，API 耗时 `16.2s → 5.38s`（`omitted=0`）。
  - **翻译协议容错与小模型防回显/术语优化**（`ocr/ai.rs` / `pipeline.rs`）：
    - `TRANS_PROMPT_VER` 升至 `p5`，精简指令消除 `glm-4v-flash` 在标题/作者后的英文复制惯性，补充 `looks_like_echoed_prose()` 长正文回显单次补译；
    - 修复 `parse_indexed_translations()` 在字典解析失败时误回退数组报错（`expected a sequence`）的问题，新增尾部说明容错与 `extract_loose_kv_map()` 脏 JSON/截断抢救；
    - 低召回兜底升级为**逐气泡干净裁剪 + 「先原样抄录再翻译」JSON（2 路并发、`temp=0.0`）**并记录 `som[i] src -> zh` 日志；实锤 `glm-4v-flash` 无法可靠读取韩文（易编造台词）后新增 `hangul_guarded` 幻觉拦截与诚实提示（建议换用 `qwen-vl` / `gpt-4o` / `glm-4v-plus`）。
  - **控制胶囊自动状态提示**（`ui/translate_overlay.rs` / `pipeline.rs`）：先武装 Smart Lock 再 `show()`，胶囊首帧左侧亮起翡翠绿圆点指示自动跟翻已就绪。
- **未添加离线翻译模型**：按计划保留在线/本地 Ollama OpenAI 兼容接口，暂不内置离线翻译权重。
- **验证（全部通过）**：`copycat` **`68` 单测** + `launcher`/`installer` **`4+4` 单测**（0 警告）+ `node --check main.js` + **`20` 用例 OCR 回归（`--release`，20/20 `drop=0`，`2.68s`）** + **`23/23` E2E** + **4 场景真实压力测试**（`jp_manga` `6/6` `1.89s`、`paper_2col` `12/13` `5.38s`、`dense_stress` `6/6` `5.22s`、`kr_manhwa` `hangul_guarded=3` 零幻觉且 `EP.12` 正常译出）。
- **校验值**：
  - `CopyCat-Portable.exe`：`8ce03104c009670bd3dfd8c6a4dd918b7ef37a04d8df35854d94a4bcf267c9fd`
  - `CopyCat-Setup.exe`：`453384e6f8fb9bc32fd7cb07358b107c7e734d0f9d0aa5127e3203b0a8958fb1`
  - Payload `CCPAYL2`：`d92084d491cc8c083bb6da7ddf25715c626f4b597ee663ca7dd4cbc3b3cbc007`

---

## [v1.2.0] - 2026-12-27（GitHub Latest）
- **新增（第二期：公式/引用占位符保护 + Smart Lock 自动翻译）**：
  - **占位符保护**（`blocks.rs` + `ai.rs`）：发送翻译前自动将 LaTeX 公式（`$$...$$` 与非货币行内 `$...$`）、行内代码（`` `...` ``）、URL 及数字引用编号（如 `[12, 13]` / `[3-5]`）替换为惰性 `⟦0⟧`..`⟦n⟧`；译回后还原（兼容 `⟦ 0 ⟧` 空格抖动），缺失占位符时记录告警且不写入 LRU 缓存；缓存协议升至 `p3`。
  - **Smart Lock 自动翻译（滚停防抖，默认关闭）**（`config.rs` / `capture/mod.rs` / `pipeline.rs` / `translate_overlay.rs` / `app.rs`）：
    - 新增配置 `auto_translate`（默认 `false`）与 `auto_translate_delay_ms`（默认 `900`，范围 `400..=3000`）；
    - 开启后先用 `Alt+T` 框定一次文献区即可锁定；滚轮滚动时立即隐藏旧译文但保留锁定，滚停满防抖延迟后用 `8×8` 灰度指纹（`< 0.1 ms`）判定画面确有变化（≥ 4 格变化）才静默触发重译；切窗、移窗/缩放/最小化、按 `Esc`、点胶囊 `×` 或暂停/关闭开关即刻撤防，零失控消耗 Token。
  - **双通道滚轮检测**（`input/hook.rs` + `input/rawinput.rs`）：新增 `bump_wheel_seq()` 并接入 `RI_MOUSE_WHEEL | RI_MOUSE_HWHEEL`，确保 `WH_MOUSE_LL` 被高权限窗口绕过时仍能可靠检测滚轮。
  - **托盘与设置页入口**（`ui/tray.rs` / `ui/settings.rs` / `ui/assets/main.{html,js}`）：托盘右键新增可勾选「↻ 自动翻译（滚停防抖）」；设置页开放开关与防抖毫秒数，并修正「翻译专用模型」提示文案。
- **验证（全部通过）**：`copycat` **`64` 单测**（0 警告）+ `20` 用例 OCR 回归（`--release`，**20/20 `drop=0`，总 `2.96s`**）+ `node --check main.js` + **`23/23` E2E** + 第二期实机专项验证（`⟦0⟧ → [12]` 还原、滚轮隐藏保留锁定、`500ms` 防抖自动重译第 2 页 `cap=7ms ocr=116ms api=2ms`、胶囊 `×` 撤防、剪贴板零污染）。
- **校验值**：
  - `CopyCat-Portable.exe`：`5da2407883bba927592d46c7596210b9d11d0628a4891419155fe832273af98e`
  - `CopyCat-Setup.exe`：`5819c9ba6c08922be6c272117496e596acc010e64189c67c2b6fa394ce0ae85b`
  - Payload `CCPAYL2`：`47d0768d953b0f40facdf7ba435e52933bf29d7087fe10ad0bdda69f2a8d92df`

---

## [v1.1.1] - 2026-12-26（GitHub Latest）
- **修复（静态源码审阅核实项）**：
  - `launcher/src/payload.rs`：V1/V2 footer 改用 `checked_add`/`checked_sub` 防溢出；`extract()` 拒绝非法路径/符号链接/硬链接/非普通文件（不再 `continue` 静默跳过），并逐级检查目标目录重解析点/符号链接防路径穿越；
  - `launcher/src/installer.rs`：不再忽略 `spawn()`、开始菜单快捷方式及 `create_dir_all()` 错误，统一汇总至完成提示；
  - `copycat/src/ocr/native/mod.rs`：`split_wide_crop_ranges()` 改为仅在真实低墨迹空白谷底切段（窄窗无谷底时适度扩窗，全段无空白时保留整行），避免劈开窄字符或连字符；
  - `copycat/src/ocr/uia.rs`：`GetText(4096)` 触及上限时不再误标 `complete=true`（回退遍历子节点防止静默丢失 4097+ 字符）；`norm()` 改为折叠连续空白为单空格，避免将 `"A B"` 与 `"AB"` 误判为重复；
  - `copycat/src/ui/translate_overlay.rs`：移除 `DT_END_ELLIPSIS` 省略号截断（最小字号仍放不下时跳过覆盖并保留原图+日志）；`resolve_vertical_overlaps()` 按 `top` 排序、安全 clamp（修复高 `< 16px` 卡片倒挂）并多轮收敛；补 `checked_bgra_len()` 校验；圆角卡片内侧实心区跳过逐像素 `sqrt`（无损加速）；
  - `copycat/src/ocr/winocr.rs`：超 `MaxImageDimension` 内部缩小后将词框坐标按 `orig / scaled` 映射回调用帧；
  - `copycat/src/capture/mod.rs`：统一 `checked_bgra_len()`（防 `w * h * 4` 溢出及超 40M 像素分配）；修复 `capture_by_printwindow()` 中 **2 处** GDI 句柄泄漏（`mem/bmp` 与 `wmem/wbmp` 失败分支）；
  - `copycat/src/input/{rawinput,hook}.rs`：`rawinput::register()` 复位状态，且 `hook::tick()` 连续 3 拍检测到物理 Alt 已释放时一并清除 `HOOK_ALT` 与 `rawinput::ALT_DOWN`，消除 UAC 切换丢 key-up 死锁；
  - `copycat/src/ocr/ai.rs` + `pipeline.rs`：`cache_key` 纳入规范化 `base_url` 与提示词版本并保留换行语义；`cache_get` 改为真 LRU；仅对 `408/409/425/429/5xx` 及网络/超时瞬时错误退避重试（`400/401/403/404` 快速失败）；支持解包带 `note` 等元字段的包装 JSON；新增 `omitted_count` 并如实提示部分未译出段落；
  - `copycat/src/ocr/blocks.rs`：底色中位采样外扩至框外 2px 环带，减轻边缘笔画干扰。
- **验证（全部通过）**：`copycat` **`61` 单测** + `launcher` **`4` 单测（×2 二进制）**（均 0 警告）+ **`20` 用例 OCR 回归（`--release`，20/20 `drop=0`）** + `node --check main.js` + **`23/23` E2E** + `e2e_overlay.png` 视觉核验。
- **校验值**：
  - `CopyCat-Portable.exe`：`a4976b85a0be2b1af0f481b09e426eedfcc5d04845224e47126973b050c5daf8`
  - `CopyCat-Setup.exe`：`680b759849ec98e70f5fb94761678dfa7aedeb7c63578a606d8abc2b0e53997c`
  - Payload `CCPAYL2`：`1a53681a45abebb5ae449dd2282b19889395f72b9634884fabdcea680bbb6c01`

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
