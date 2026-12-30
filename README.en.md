# CopyCat

[简体中文](README.md) | **English**

> A Rust-based Windows screen text capture and **in-place image translation** tool: **hold `Alt` + right-drag to extract text; press `Alt+T` to overlay translations directly over images.**

Built for **online courses, slides, PDFs, two-column research papers, multilingual manga/manhwa, coding problems, and web tables** where visible text cannot be selected normally.
**Pure native Rust + ONNX Runtime (zero Python dependency)**, bundling **PP-OCRv5 mobile (Chinese / English / Japanese + Korean offline OCR)** and a minimalist **Win11 Fluent workbench** (Light / Dark / System theme).

---

## Key Features

### 1. Screen Text Capture (`Alt` + Right-Drag / `Alt+Q`)
- **Non-intrusive right-click**: Triggers only when dragging with the right mouse button while holding `Alt`; normal context menus remain untouched.
- **Four-tier extraction pipeline**: **UI Automation** (exact, millisecond-level on web pages, Win32, and Electron) → **Local PP-OCRv5** (default engine; CN/EN/JP + automatic Korean fallback) → **Windows OCR** (optional fast engine) → **Vision AI fallback** (handwritten equations / blurry captures).
- **Layout & OCR enhancements**: Recursive **XY-Cut** reading order for two-column papers (with horizontal whitespace-band fallback for full-width figures), vertical CJK rotation, PCA deskewing, adaptive margins, ink-valley splitting for ultra-wide lines, and math bracket/matrix post-processing.
- **Scenario post-processing**: `general` (conservative default) / `oj_code` (code cleanup & OJ line-number stripping) / `math_matrix` (equations & C adjacency-matrix reconstruction) / `all` (full cleanup).

### 2. In-Place Image Translation (`Alt+T`, clipboard untouched)
- **Native Win32 ARGB rounded overlay**: Adaptive foreground/background matching (light-on-dark / dark-on-light), zero ghosting, and automatic passthrough for emails, URLs, pure numbers, and unchanged blocks.
- **5-button floating control capsule**: `看原文 | 穿透 | 钉住 | 字号 | ×` (Original | Click-through | Pin | Font Size | Close) — cycle font sizes live with **zero extra API calls** across `auto` (60th-percentile upper-median harmony), `auto-2`, `auto+2`, and `11 / 14 / 16 / 19 / 22px`.
- **Multilingual & comic support**: Built-in 18,383-char CN/EN/JP dictionary + lazy-loaded Korean `PP-OCRv5` recognizer (11,172 modern Hangul syllables, auto-fallback on low recall); supports **RTL** vertical Japanese manga bubbles and bilinear inverse-affine rotated cards for tilted lines (`≥ 5°`) without overlap.
- **Optional Smart Lock auto-translate (off by default)**: Frame a reading region once with `Alt+T`; scrolling hides the overlay while keeping the lock armed, and once scrolling settles, an `8×8` grayscale fingerprint (`< 0.1 ms`) triggers silent re-translation only if the image actually changed. Switching/moving/minimizing the window, pressing `Esc`, or clicking `×` disarms immediately.
- **Academic token protection & context consistency**: Masks LaTeX formulas (`$$...$$` / `$...$`), inline code, URLs, and citation indices (`[12, 13]`) with `⟦k⟧` placeholders before translation and restores them afterward. Supports `glossary.txt` (up to 40 entries) and compact rolling context (`≤ 160` chars).
- **Speed & refusal resilience**: Shared `ureq::Agent` HTTP/TLS connection pool, `8 items × 3 workers` concurrency, and a 1,024-entry true LRU cache. Automatically bisects chunks on structured moderation errors (`1301` / `content_filter`) so innocent lines still translate, and filters out polite refusal messages instead of pasting them onto images.

### 3. Editable Dual Prompts & Local Fallback
- Edit `ocr_prompt.txt` (AI Vision OCR prompt) and `translate_prompt.txt` (in-place translation prompt with `{target}` / `{max_idx}`) directly in Settings, each with a **Reset to Default** button.
- In `hybrid` mode, if AI Vision OCR fails or refuses and local `PP-OCRv5` already produced text, CopyCat seamlessly falls back to the local result without ever writing refusal text to the clipboard.

### 4. Security & Privacy
- **Write-only API Key**: Stored encrypted via Windows **DPAPI**; the Settings UI never sends the plaintext key back to WebView JS (shows saved status only, keeps existing key when left blank, deletes only on explicit Clear, and reuses saved keys for model fetch/connection tests only on the same origin).
- **Transport security**: Only **`https://`** and loopback (`localhost` / `127.0.0.1` / `::1`) are allowed by default. To preserve self-hosted LAN diversity (e.g. `http://192.168.x.x:11434/v1` Ollama), plaintext non-loopback HTTP can be explicitly enabled via **"允许非本机明文 HTTP"** in Settings (off by default).
- **Hardened WebView2 sandbox**: Strict **CSP** (`default-src 'none'; connect-src 'none'; ...`), DevTools/context menu/error pages disabled, external navigation and popup windows blocked.
- **Full diagnostics redaction**: Exported diagnostic ZIPs redact `uia:`, `raw:`, `paddle:`, `ai:`, `translate sample:`, `som[i]`, refusal/rejection replies, legacy untagged continuation lines, URL query secrets, `Bearer` tokens, and `sk-...` keys; `log::log()` escapes newlines so entries stay strictly single-line.

### 5. Win11 Fluent Workbench & Built-in Update Checker
- Frameless WebView2 UI (Light / Dark / System), collapsible parameter drawer, concatenation mode, searchable history with UTF-8-safe JSON import/export, editable preview (`Ctrl+Enter` to copy), one-click CN/EN translation, rotating logs, and redacted diagnostics export.
- **Built-in update checker**: Available from both the tray menu (`↻ 检查更新`) and Settings → Version & Updates. Uses GitHub Releases API first and falls back to the rate-limit-free `releases/latest` `302` redirect on `403 / 429`. Startup checks are **off by default**; updates only open the allowlisted official HTTPS release page in your default browser — never silently downloading or executing unsigned binaries.

---

## Download & Usage

Grab the latest build from [Releases](https://github.com/qian-qian111/CopyCat/releases) (**no Python required**; requires Edge WebView2 Runtime, built into Windows 11):

- **`CopyCat-Portable.exe`** (~**37.2 MB**, bundles CN/EN/JP + Korean PP-OCRv5 models)
  - Double-click to run; verifies the `CCPAYL2` SHA-256 payload and extracts to `%LOCALAPPDATA%\CopyCat\app\`.
  - **True portable mode**: Place an empty `portable.flag` beside the EXE (or pass `--portable`) to keep runtime files, config, history, and WebView2 cache inside a local `CopyCat-data\` folder.
  - Uninstall: `CopyCat-Portable.exe --uninstall`.
- **`CopyCat-Setup.exe`** (~**37.2 MB**)
  - Per-user installer (no admin required) to `%LOCALAPPDATA%\Programs\CopyCat`, creating Desktop/Start Menu shortcuts and an uninstall entry.
- **`SHA256SUMS.txt`**: Standalone checksum file attached to every release.

> **Code signing & checksums**: Releases are currently unsigned (no paid code-signing certificate). If Windows SmartScreen warns on first launch, click **More info → Run anyway**. The trailing `CCPAYL2` SHA-256 guards against corrupted downloads, not publisher identity — always download from the official GitHub Releases page and verify `SHA256SUMS.txt` or the release asset `digest`.

### Quick Reference

| Action | Behavior |
|---|---|
| `Alt` + Right-drag | Capture text using current mode (default `UIA → PP-OCRv5 → Vision AI`) |
| `Shift` + `Alt` + Right-drag | Skip UIA and force local PP-OCRv5 |
| `Alt+Q` | Open fullscreen selection overlay (left-drag to capture) |
| `Alt+T` | In-place image translation overlay (clipboard untouched) |
| `Alt+W` | Pause / resume capture (and disarm Smart Lock) |
| `Esc` | Cancel selection / hide overlay and disarm Smart Lock |
| `Ctrl+Enter` | Save and copy text from the workbench preview box |
| Double-click tray icon | Open main window (workbench / drawer / logs / settings) |

---

## Testing & Reproducibility

- **Automated CI** ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)): Runs on `windows-latest` for every push/PR — verifies version consistency across `Cargo.toml` and `.rc` files, `node --check copycat/src/ui/assets/main.js`, `deps-manifest.json` validity, and all unit tests for `copycat` and `launcher` (no external ONNX weights required).
- **Pinned external dependencies**: [`copycat/deps-manifest.json`](copycat/deps-manifest.json) records exact byte sizes, versions, upstream sources, and SHA-256 hashes for all 5 model/dictionary files plus `onnxruntime.dll` and `WebView2Loader.dll`. `package.py` verifies every entry before bundling.
- **Benchmark & E2E scope (disclosed honestly)**:
  - The 20-case tiered OCR benchmark (`gradient_eval_pipeline`, `--release`) is `#[ignore]` and requires the external ONNX weights listed in `deps-manifest.json`;
  - Live webpage, manga/manhwa stress tests, and Win32 E2E suites are run locally by the author (third-party test images and API keys are not committed).
  - **Documentation policy**: `README.md` / `README.en.md` are updated on major/minor releases (e.g. `v1.0 → v1.1 → v1.3.4`); granular patch notes live in [`CHANGELOG.md`](CHANGELOG.md).

---

## Project Layout

```text
CopyCat/
├── .github/workflows/ci.yml    # Windows CI (versions / JS syntax / unit tests)
├── LICENSE                     # GPL-3.0
├── README.md                   # Simplified Chinese (default)
├── README.en.md                # English
├── CHANGELOG.md
├── copycat/                    # Main app (Rust + WebView2 + native ONNX Runtime)
│   ├── Cargo.toml
│   ├── build.rs                # Bundles frontend assets + Windows VERSIONINFO / manifest
│   ├── deps-manifest.json      # Pinned sizes, versions, sources & SHA-256 for external bins
│   ├── package.py              # Verifies deps & builds CCPAYL2 Portable / Setup / SHA256SUMS.txt
│   ├── dist/
│   │   ├── WebView2Loader.dll
│   │   └── 使用说明.md
│   ├── res/                    # Icon, manifest, and .rc resources
│   └── src/
│       ├── main.rs / app.rs / pipeline.rs
│       ├── capture/            # BitBlt / PrintWindow capture, fingerprints & selection overlay
│       ├── core/               # Config, DPAPI, clipboard, history, single-line log, diagnostics, updater, autostart
│       ├── input/              # Low-level hook, Raw Input wheel tracking & global hotkeys
│       ├── ocr/
│       │   ├── native/         # Offline PP-OCRv5 (CN/EN/JP + lazy Korean)
│       │   ├── uia.rs / winocr.rs / ai.rs / blocks.rs / paddle.rs
│       │   ├── postfix.rs / rules.rs / types.rs
│       ├── text/clean.rs
│       └── ui/                 # Tray, toast, translation overlay, WebView2 (CSP/nav guard), IPC, settings
└── launcher/                   # Self-extracting portable launcher & per-user installer
    ├── Cargo.toml
    ├── build.rs
    ├── res/
    └── src/                    # main.rs / installer.rs / payload.rs / splash.rs
```

---

## Building from Source

### Prerequisites
- Windows 10 / 11 + Rust toolchain (`x86_64-pc-windows-gnu` or `msvc`; `windres` required for `gnu` resources)
- Python 3.10+ (only for `package.py`; zero Python dependency at runtime)
- External binaries (not committed to Git due to size/licensing; must match `copycat/deps-manifest.json`):
  - `copycat/models/`: `ch_PP-OCRv5_det_mobile.onnx`, `ch_PP-OCRv5_rec_mobile.onnx`, `ppocrv5_keys.txt`, plus optional `korean_PP-OCRv5_mobile_rec.onnx` & `ppocrv5_korean_dict.txt`
  - `copycat/runtime/onnxruntime.dll` (Windows x64, compatible with `ort = 2.0.0-rc.15` / `api-23`)
  - `copycat/dist/WebView2Loader.dll` (x64, included or verifiable via manifest)

### Build & Package Commands

```powershell
# 1. Run unit tests
cd copycat && cargo test
cd ..\launcher && cargo test

# 2. Build release binaries & package (verifies deps-manifest.json and writes SHA256SUMS.txt)
cd ..\copycat && cargo build --release
cd ..\launcher && cargo build --release
cd ..\copycat && python package.py --version v1.3.4
```

---

## License

Licensed under [GPL-3.0](LICENSE).
