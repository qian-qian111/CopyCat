# CopyCat

**简体中文** | [English](README.en.md)

> 基于 Rust 的 Windows 屏幕划选取字与**图内原位翻译**工具：**`Alt` + 右键拖框即取字，`Alt+T` 在原图位置直接覆盖译文。**

面向**网课视频、PPT、PDF、双栏学术论文、多语种漫画、编程题与网页表格**等“看得见却选不中”的场景。
**纯原生 Rust + ONNX Runtime（零 Python 依赖）**，内置 **PP-OCRv5 mobile（中 / 英 / 日 + 韩文离线识别）** 与 **Win11 Fluent 极简工作台**（浅色 / 深色 / 跟随系统）。

---

## 核心特性

### 1. 屏幕取字（`Alt` + 右键 / `Alt+Q`）
- **不干扰日常右键**：仅按住 `Alt` 拖框才触发；普通右键菜单完全不受影响。
- **四级通道**：**UIA 精确取字**（网页 / Win32 / Electron 零误差毫秒级）→ **本地 PP-OCRv5**（默认引擎，中/英/日 + 韩文自动切换）→ **Windows OCR**（可选快引擎）→ **视觉 AI 回退**（手写公式 / 模糊截图）。
- **版面与算法增强**：双栏论文递归 **XY-Cut**（含通栏图表水平空白带回退拆分）、竖排中文旋转识别、倾斜矫正、自适应留白、超宽行空白谷底切段、数学括号与矩阵结构后处理。
- **场景化后处理**：`general`（通用保守）/ `oj_code`（代码与 OJ 行号剔除）/ `math_matrix`（公式与 C 邻接矩阵重建）/ `all`（完整清洗）。

### 2. 图内原位翻译（`Alt+T`，不污染剪贴板）
- **纯 Win32 ARGB 软边圆角覆盖层**：底色自适应（浅底深字 / 深底浅字）、零重影、邮箱/URL/纯数字/未变化块自动透出。
- **5 键浮动控制胶囊**：`看原文 | 穿透 | 钉住 | 字号 | ×`——点击**字号**可在 `auto`（60% 上中位数整页均衡）、`auto-2`、`auto+2`、`11 / 14 / 16 / 19 / 22px` 间**零 API 请求实时重绘**。
- **多语种与漫画适配**：内置中/英/日 18,383 字符字库 + 韩文 `PP-OCRv5` 识别模型（11,172 现代音节，按需懒加载，`auto` 模式低召回自动切韩文）；支持日漫竖排 **RTL** 气泡与倾斜行（`≥ 5°`）双线性逆仿射旋转卡片防叠字。
- **Smart Lock 可选自动翻译（默认关闭）**：先用 `Alt+T` 框定阅读区，滚轮滚动时隐藏并保持锁定，滚停防抖后以 `8×8` 灰度指纹（`< 0.1 ms`）确认画面变化再静默重译；切窗 / 移窗 / 最小化 / `Esc` / 胶囊 `×` 即刻撤防。
- **学术保护与上下文一致性**：公式（`$$...$$` / `$...$`）、代码、URL 与 `[12, 13]` 引用编号自动替换为 `⟦k⟧` 占位符保护；支持 `glossary.txt` 术语表（最多 40 条）与 `≤ 160` 字滚动短上下文注入。
- **速度与容错**：全局 `ureq::Agent` HTTP/TLS 连接池、`8 条 × 3 路` 并发、1024 条真 LRU 缓存；遇到 `1301` / `content_filter` / 礼貌拒译时自动递归二分隔离，保留其余正常句子且绝不把拒译话术贴到画面上。

### 3. 可自定义双提示词与本地回退
- 设置页支持直接编辑 `ocr_prompt.txt`（AI 识图提示词）与 `translate_prompt.txt`（图内翻译提示词，支持 `{target}` / `{max_idx}`），各附**「重置原始提示词」**按钮。
- `hybrid` 模式下若 AI 识图拒识或失败且本地 `PP-OCRv5` 已有结果，自动回退至本地识别文本，绝不把拒识话术写入剪贴板。

### 4. 安全与隐私设计
- **API Key 只写不读**：Windows **DPAPI** 加密存储；设置页绝不把明文 Key 回传至 WebView JS（仅显示保存状态，留空保存保持不变，点「清除」才删除；拉取模型/测试连接仅在同源时复用已存 Key）。
- **传输协议安全**：默认仅允许 **`https://`** 与本机回环（`localhost` / `127.0.0.1` / `::1`）；保留开源局域网自部署多样性——若需连接非本机明文 HTTP（如局域网 Ollama `http://192.168.x.x:11434/v1`），可在设置页显式开启**「允许非本机明文 HTTP」**（默认关闭）。
- **WebView2 沙箱收紧**：启用严格 **CSP**（`default-src 'none'; connect-src 'none'; ...`）、禁用开发者工具/右键菜单/错误页、拦截所有外部导航与弹窗。
- **诊断包全路径脱敏**：导出诊断 ZIP 时统一脱敏 `uia:` / `raw:` / `paddle:` / `ai:` / `translate sample:` / `som[i]` / 拒译与 `AI 拒识:` 文本、无时间戳续行以及 URL 参数 / Bearer / `sk-...` 密钥；`log::log()` 强制单行写入防换行绕过。

### 5. Win11 Fluent 工作台与检查更新
- 无边框 WebView2 界面（浅色 / 深色 / 跟随系统）、可折叠参数抽屉、连取拼接、历史搜索 / 安全 UTF-8 导入导出、预览编辑（`Ctrl+Enter` 复制）、一键中英翻译、日志轮转与脱敏诊断包导出。
- **内置检查更新**：托盘右键 `↻ 检查更新` 与设置页「版本与更新」卡片均可一键检查新版（优先 GitHub Releases API，遇 `403 / 429` 限流自动切 `releases/latest` `302` 跳转通道）；默认不自动联网，可按需开启「启动时自动检查更新」；仅校验官方 HTTPS 白名单后用默认浏览器打开，绝不静默下载执行未签名二进制。

---

## 下载与使用

前往 [Releases](https://github.com/qian-qian111/CopyCat/releases) 下载（**无需 Python 环境**，系统需具备 Edge WebView2 运行时，Windows 11 已自带）：

- **`CopyCat-Portable.exe`**（约 **37.2 MB**，内含中/英/日 + 韩文 PP-OCRv5 模型）
  - 双击即用，首次启动校验 `CCPAYL2` SHA-256 后释放至 `%LOCALAPPDATA%\CopyCat\app\`。
  - **真便携模式**：在 EXE 同级放置空文件 `portable.flag` 或传 `--portable`，运行环境、配置、历史与 WebView2 缓存均集中在同级 `CopyCat-data\` 中。
  - 卸载：`CopyCat-Portable.exe --uninstall`。
- **`CopyCat-Setup.exe`**（约 **37.2 MB**）
  - 无需管理员权限，一键安装到 `%LOCALAPPDATA%\Programs\CopyCat`，自动创建桌面/开始菜单快捷方式及系统卸载项。
- **`SHA256SUMS.txt`**：随每个 Release 提供的独立校验文件。

> **关于代码签名与校验**：安装包暂未购置付费代码签名证书，首次运行若弹出 Windows SmartScreen 拦截，点击「更多信息 → 仍要运行」即可。文件尾部的 `CCPAYL2` SHA-256 用于防下载损坏，不替代发布者数字签名；请务必从官方 GitHub Release 下载并核对 `SHA256SUMS.txt` / Release 附件 `digest`。

### 常用操作

| 操作 | 效果 |
|---|---|
| `Alt` + 鼠标右键拖框 | 按当前模式取字并写入剪贴板（默认 `UIA → PP-OCRv5 → 视觉 AI`） |
| `Shift` + `Alt` + 右键拖框 | 临时跳过 UIA，强制使用本地 PP-OCRv5 |
| `Alt+Q` | 弹出全屏框选遮罩（左键拖框取字） |
| `Alt+T` | 图内原位翻译覆盖层（不改剪贴板） |
| `Alt+W` | 暂停 / 恢复取字（并撤防自动翻译锁定） |
| `Esc` | 取消框选 / 隐藏译文覆盖层并撤防锁定 |
| `Ctrl+Enter` | 在主界面预览框中保存并复制当前文本 |
| 双击托盘图标 | 打开主界面（工作台 / 参数抽屉 / 日志 / 设置） |

---

## 测试与可复现性说明

- **CI 自动验证**（[`.github/workflows/ci.yml`](.github/workflows/ci.yml)）：每次推送/PR 在 `windows-latest` 上校验版本号一致性、`node --check copycat/src/ui/assets/main.js`、`deps-manifest.json` 合法性，以及 `copycat` 与 `launcher` 的全部单元测试（不依赖外部 ONNX 权重）。
- **外部二进制校验清单**：[`copycat/deps-manifest.json`](copycat/deps-manifest.json) 固定记录了 5 个模型/字典文件与 `onnxruntime.dll` / `WebView2Loader.dll` 的精确字节数、版本、来源及 SHA-256；`package.py` 打包前会逐项强校验。
- **基准与端到端边界（如实说明）**：
  - 本地 20 用例分层 OCR 回归（`gradient_eval_pipeline`，`--release`）标记为 `#[ignore]`，需自行备齐 `deps-manifest.json` 所列 ONNX 模型后运行；
  - 真实网页、韩漫/日漫压测与 Win32 真窗口 E2E 属于作者本机回归结果（不随仓提交第三方测试图片或私钥），仓库本身只提供可自动复现的单元测试与 CI 检查。
  - **版本文档约定**：`README.md` / `README.en.md` 在大/次版本（如 `v1.0 → v1.1 → v1.3`）集中更新；细分修订细节见 [`CHANGELOG.md`](CHANGELOG.md)。

---

## 目录结构

```text
CopyCat/
├── .github/workflows/ci.yml    # Windows CI（版本一致性 / JS / 单元测试）
├── LICENSE                     # GPL-3.0
├── README.md                   # 简体中文（默认主页）
├── README.en.md                # English
├── CHANGELOG.md
├── copycat/                    # 主程序（Rust + WebView2 + 原生 ONNX Runtime）
│   ├── Cargo.toml
│   ├── build.rs                # 内嵌前端资源 + Windows VERSIONINFO / 清单编译
│   ├── deps-manifest.json      # 外部模型与 DLL 固定版本、来源及 SHA-256
│   ├── package.py              # 校验依赖并生成 CCPAYL2 便携版 / 安装版 / SHA256SUMS.txt
│   ├── dist/
│   │   ├── WebView2Loader.dll
│   │   └── 使用说明.md
│   ├── res/                    # 图标、manifest、rc 资源
│   └── src/
│       ├── main.rs / app.rs / pipeline.rs
│       ├── capture/            # BitBlt / PrintWindow 抓屏、指纹与框选遮罩
│       ├── core/               # 配置、DPAPI、剪贴板、历史、单行日志、诊断脱敏导出、检查更新、自启
│       ├── input/              # 低级钩子、Raw Input 双通道滚轮、全局热键
│       ├── ocr/
│       │   ├── native/         # PP-OCRv5（中/英/日 + 韩文懒加载）离线引擎
│       │   ├── uia.rs / winocr.rs / ai.rs / blocks.rs / paddle.rs
│       │   ├── postfix.rs / rules.rs / types.rs
│       ├── text/clean.rs
│       └── ui/                 # 托盘、提示气泡、图内翻译覆盖层、WebView2（CSP/导航隔离）、IPC、设置
└── launcher/                   # 自解压启动器（launcher）与一键安装器（installer）
    ├── Cargo.toml
    ├── build.rs
    ├── res/
    └── src/                    # main.rs / installer.rs / payload.rs / splash.rs
```

---

## 从源码构建

### 环境要求
- Windows 10 / 11 + Rust 工具链（`x86_64-pc-windows-gnu` 或 `msvc`；`gnu` 目标需 `windres`）
- Python 3.10+（仅用于 `package.py` 打包；运行时零 Python 依赖）
- 外部依赖（因体积与许可未提交至 Git，须匹配 `copycat/deps-manifest.json` 校验和）：
  - `copycat/models/`：`ch_PP-OCRv5_det_mobile.onnx`、`ch_PP-OCRv5_rec_mobile.onnx`、`ppocrv5_keys.txt`，可选 `korean_PP-OCRv5_mobile_rec.onnx` + `ppocrv5_korean_dict.txt`
  - `copycat/runtime/onnxruntime.dll`（Windows x64，`ort = 2.0.0-rc.15` / `api-23`）
  - `copycat/dist/WebView2Loader.dll`（x64，已在仓内或可按清单核验）

### 构建与打包命令

```powershell
# 1. 运行单元测试
cd copycat && cargo test
cd ..\launcher && cargo test

# 2. 编译 Release 并打包（自动校验 deps-manifest.json 并输出 SHA256SUMS.txt）
cd ..\copycat && cargo build --release
cd ..\launcher && cargo build --release
cd ..\copycat && python package.py --version v1.3.4
```

---

## 开源许可

本项目遵循 [GPL-3.0](LICENSE) 许可证开源。
