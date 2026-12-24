# CopyCat

> 基于 Rust 的 Windows 屏幕划选取字工具：**按住 `Alt` + 右键拖框，松手即进剪贴板。**

面向**网课视频、PPT、PDF、编程题、多栏网页与表格**等“看得见却选不中”的场景。
**纯原生 Rust + ONNX Runtime（零 Python 依赖）**，内置 **PP-OCRv5 mobile** 离线模型与 **Win11 Fluent 极简工作台**（支持浅色 / 深色 / 跟随系统主题）。

---

## 核心特性

- **不干扰日常右键**：仅按住 `Alt` 时右键拖框才触发；普通右键菜单完全不受影响。
- **UIA 精确取字优先**：网页、Win32 控件、Electron 应用优先通过 UI Automation 直接读取原文（零误差、毫秒级）；视频、图片、Canvas 等自动回退 OCR。
- **原生 PP-OCRv5 离线引擎**：基于 `ort` 动态加载 `onnxruntime.dll`，自带 18,383 字符字典（覆盖常见希腊字母、上下标与数学符号，手写体增强），无需安装 Python。
- **版面与算法增强**：
  - 多栏文档递归 **XY-Cut** 阅读顺序排序（防误拆表格）；
  - 竖排中文自动逆时针旋转 90° 识别；
  - 倾斜文本（8°–45°）PCA 旋转矫正裁剪与主轴防截断余量；
  - 自适应边缘留白、小字号自动放大、边缘表格分隔线剥离与墨迹紧凑裁剪；
  - 字符级置信度与数学括号失配/漏字检测，混合模式更精准地决定是否回退视觉 AI。
- **三种识别模式**：本地离线（`local`）/ 混合模式（`hybrid`，默认）/ 纯 AI（`ai`），支持 OpenAI 兼容视觉接口（智谱 GLM / 通义千问 / OpenAI / Ollama / 自定义），API Key 使用 Windows **DPAPI** 加密存储。
- **场景化后处理**：支持 `general`（通用保守）/ `oj_code`（OJ 代码与连续行号剔除）/ `math_matrix`（教材公式与 C 邻接矩阵重建）/ `all`（完整清洗）。
- **Win11 Fluent 工作台**：WebView2 内嵌无边框界面，支持**浅色 / 深色 / 跟随系统**切换、可折叠参数抽屉、连取拼接、历史搜索/导入导出、预览编辑（`Ctrl+Enter` 复制）、一键中英翻译及日志轮转/诊断包导出。
- **单文件便携版 & 安装版**：自解压带 `CCPAYL2` SHA-256 完整性校验，支持 `portable.flag` / `--portable` 真便携隔离模式。

---

## 下载与使用

前往 [Releases](https://github.com/qian-qian111/CopyCat/releases) 下载（**无需 Python 环境**，系统需具备 Edge WebView2 运行时，Windows 11 已自带）：

- **`CopyCat-Portable.exe`**（约 **29.1 MB**，解压后约 49 MB）
  - 双击即用，首次启动校验 SHA-256 后释放至 `%LOCALAPPDATA%\CopyCat\app\`。
  - **真便携模式**：在 EXE 同级放置空文件 `portable.flag` 或传 `--portable`，运行环境、配置、历史与 WebView2 缓存均集中在同级 `CopyCat-data\` 中。
  - 卸载：`CopyCat-Portable.exe --uninstall`。
- **`CopyCat-Setup.exe`**（约 **29.1 MB**）
  - 无需管理员权限，一键安装到 `%LOCALAPPDATA%\Programs\CopyCat`，自动创建桌面/开始菜单快捷方式及系统卸载项。

> **提示**：安装包目前未购置代码签名证书，首次运行若弹出 Windows SmartScreen 拦截，点击「更多信息 → 仍要运行」即可。

### 常用操作

| 操作 | 效果 |
|---|---|
| `Alt` + 鼠标右键拖框 | 按当前模式取字并写入剪贴板 |
| `Shift` + `Alt` + 右键拖框 | 临时跳过 UIA，强制使用本地 PP-OCRv5 |
| `Alt+Q` | 弹出全屏框选遮罩（左键拖框取字） |
| `Alt+W` | 暂停 / 恢复取字 |
| `Esc` | 取消当前框选 |
| `Ctrl+Enter` | 在主界面预览框中保存并复制当前文本 |
| 双击托盘图标 | 打开主界面（工作台 / 参数抽屉 / 日志 / 设置） |

---

## 离线基准参考（20 用例梯度评测 · PP-OCRv5）

在本地 20 个分层难度合成与渲染用例（L1 印刷/代码/基础公式 → L2 深色代码/希腊公式/表格/紧裁剪 → L3 双栏论文/竖排/倾斜 14°/楷体/OJ 行号 → L4 行楷/低对比度模糊/极小字/双栏公式/倾斜 26°）上全链路实测（`--release`）：

| 指标 | 数值 |
|---|---|
| 平均字符错误率（CER） | **2.91%** |
| L1 / L2 / L3 / L4 分层平均 CER | **0.74%** / **5.53%** / **0.33%** / **5.12%** |
| 20 用例总推理耗时（CPU） | **2312 ms** |
| 典型 `0.00%` CER 用例 | 印刷中文、中英技术文、基础 C 代码（含独立 `}`）、表格、双栏论文、竖排中文、楷体、行楷、OJ 行号、14° 倾斜 |

> **诚实边界**：密集希腊字母公式（如 `∃` / `γ` / `∏`）、严重低对比度模糊截图以及草稿纸手写演算属于轻量 mobile 模型的客观瓶颈；混合模式下质量评估会将其压低并自动交由视觉 AI 兜底。

---

## 目录结构

```text
CopyCat/
├── LICENSE                 # GPL-3.0
├── README.md
├── copycat/                # 主程序（Rust + WebView2 + 原生 ONNX Runtime）
│   ├── Cargo.toml
│   ├── build.rs            # 内嵌 main.html/css/js + Windows 资源与清单编译
│   ├── package.py          # 生成 CCPAYL2 单文件便携版与安装版 SFX
│   ├── dist/
│   │   ├── WebView2Loader.dll
│   │   └── 使用说明.md
│   ├── res/                # 图标、manifest、rc 资源
│   └── src/
│       ├── main.rs / app.rs / pipeline.rs
│       ├── capture/        # BitBlt / PrintWindow 抓屏与框选遮罩
│       ├── core/           # 配置、DPAPI 加密、剪贴板、历史、日志、诊断导出、自启
│       ├── input/          # 低级鼠标钩子、Raw Input、全局热键
│       ├── ocr/
│       │   ├── native/     # PP-OCRv5/v4 离线引擎（mod / img / det / rec）
│       │   ├── uia.rs / winocr.rs / ai.rs / paddle.rs
│       │   ├── postfix.rs / rules.rs / types.rs
│       ├── text/clean.rs   # 同行合并、折行合并、前缀/点赞数清洗、去重
│       └── ui/             # 托盘、气泡提示、WebView2 宿主、IPC、设置及前端资源
└── launcher/               # 自解压启动器（launcher）与一键安装器（installer）
    ├── Cargo.toml
    ├── build.rs
    ├── res/
    └── src/                # main.rs / installer.rs / payload.rs / splash.rs
```

---

## 从源码构建

### 环境要求
- Windows 10 / 11 + Rust 工具链（`x86_64-pc-windows-gnu` 或 `msvc`；`gnu` 目标需 `windres`）
- Python 3.10+（仅用于运行 `package.py` 打包，运行时零 Python 依赖）
- 外部二进制（**因体积与许可原因未提交至 Git 历史**）：
  1. **PP-OCRv5 mobile 模型与字典** → 放入 `copycat/models/`：
     - `ch_PP-OCRv5_det_mobile.onnx`
     - `ch_PP-OCRv5_rec_mobile.onnx`
     - `ppocrv5_keys.txt`
     （也可使用 [PaddleOCR](https://github.com/PaddlePaddle/PaddleOCR) / [RapidOCR](https://github.com/RapidAI/RapidOCR) 导出的对应 ONNX 模型；若自行将 server 级模型放入用户 `<data_dir>/models/` 也会自动优先加载。）
  2. **`onnxruntime.dll`** → 放入 `copycat/runtime/onnxruntime.dll`（须兼容 `ort = 2.0.0-rc.15` / `api-23`，如通过 ONNX Runtime 官方 Release 获取）。

### 构建与打包命令

```powershell
# 1. 运行单元测试
cargo test --manifest-path copycat/Cargo.toml
cargo test --manifest-path launcher/Cargo.toml

# 2. 编译 Release 主程序与启动器/安装器
cargo build --release --manifest-path copycat/Cargo.toml
cargo build --release --manifest-path launcher/Cargo.toml

# 3. 打包单文件便携版 & 安装版（输出至 copycat/dist/）
python copycat/package.py
```

---

## 常用配置项

所有设置均可在主界面与「设置」页直接修改，保存在 `%APPDATA%\CopyCat\config.txt`（便携模式位于 `CopyCat-data\data\config.txt`）：

| 配置键 | 默认值 | 说明 |
|---|---|---|
| `ocr_mode` | `hybrid` | `local` 本地 / `hybrid` 混合 / `ai` 纯 AI |
| `engine` | `paddle` | `paddle`（PP-OCRv5 离线）/ `win`（Windows OCR） |
| `uia_first` | `true` | 优先通过 UI Automation 直接读取控件/网页文本 |
| `post_mode` | `general` | `general` / `oj_code` / `math_matrix` / `all` |
| `theme` | `system` | 界面主题：`system` 跟随系统 / `light` 浅色 / `dark` 深色 |
| `hotkey_pick` / `hotkey_toggle` | `Alt+Q` / `Alt+W` | 框选与暂停热键 |
| `concat_mode` | `false` | 连取拼接模式 |
| `preview_before_copy` | `false` | 识别后先预览编辑再手动复制 |
| `history_limit` | `10` | 历史保留条数（`1–50`） |
| `ai_fallback_score` | `0.85` | 混合模式低质量触发阈值（`0–1`） |
| `ai_api_key_enc` | 空 | 使用 Windows DPAPI 加密保存的视觉 AI Key |

> 配置了 `ai_api_key` 后，仅在触发 AI 回退或手动翻译时才向你设置的接口发送数据；留空则完全离线运行。

---

## 许可证与致谢

- 本项目源码采用 [GPL-3.0](LICENSE) 许可证开源。
- 离线 OCR 模型来源：[PaddleOCR](https://github.com/PaddlePaddle/PaddleOCR)（Apache-2.0），经 [RapidOCR](https://github.com/RapidAI/RapidOCR) 转换分发。
- 推理运行时：[ONNX Runtime](https://github.com/microsoft/onnxruntime)（MIT）与 [ort](https://github.com/pykeio/ort)。
- 界面运行时：Microsoft Edge WebView2（`webview2-com` / `WebView2Loader.dll`）。
