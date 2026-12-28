//! 配置：极简 key=value 文件，放在 %APPDATA%\CopyCat\config.txt（或便携版 data\config.txt）。
//! 内存快照 `CURRENT` 为运行期单一事实源，避免各模块重复读盘造成状态错拍。
use std::path::PathBuf;
use std::sync::{Mutex, RwLock};

static CURRENT: RwLock<Option<Config>> = RwLock::new(None);
static UPDATE_LOCK: Mutex<()> = Mutex::new(());

/// 获取运行期当前配置快照（首次调用自动从磁盘懒加载）。
pub fn current() -> Config {
    if let Ok(g) = CURRENT.read() {
        if let Some(c) = g.as_ref() {
            return c.clone();
        }
    }
    reload()
}

/// 用磁盘最新内容刷新内存快照并返回克隆。
pub fn reload() -> Config {
    let c = Config::load();
    set_current(c.clone());
    c
}

/// 更新内存快照（不写盘）。
pub fn set_current(c: Config) {
    if let Ok(mut g) = CURRENT.write() {
        *g = Some(c);
    }
}

/// 原子更新配置：串行化 read-modify-save-publish，避免并发更新互相覆盖。
pub fn update<F: FnOnce(&mut Config)>(f: F) -> Config {
    let _guard = UPDATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut c = current();
    f(&mut c);
    c.save();
    set_current(c.clone());
    c
}

#[derive(Clone, Debug)]
pub struct Config {
    /// OCR 引擎: "win" = Windows OCR(快), "paddle" = PaddleOCR(更准，默认)
    pub engine: String,
    /// 识别模式: "local" 本地 / "ai" 纯AI / "hybrid" 混合（默认）
    pub ocr_mode: String,
    /// 优先用 UI Automation 直接读界面/网页文字（拿到就不走 OCR）
    pub uia_first: bool,
    /// 混合模式：本地质量分低于 ai_fallback_score 时调用 AI
    pub ai_on_low_quality: bool,
    /// 混合模式：本地结果像数学公式/代码时调用 AI
    pub ai_on_math_code: bool,
    /// 混合模式：本地结果可疑（乱码）时调用 AI
    pub ai_on_suspicious: bool,
    /// 识别历史保留条数（1~50）
    pub history_limit: usize,
    /// 右键拖动多少像素才算划选
    pub drag_threshold: i32,
    /// 拖动结束时是否吞掉软件自带的右键菜单
    pub suppress_menu: bool,
    /// 取字热键
    pub hotkey_pick: String,
    /// 暂停/恢复热键
    pub hotkey_toggle: String,
    /// 图内原位翻译热键（默认 Alt+T，不覆盖剪贴板）
    pub hotkey_translate: String,
    /// OCR 语言（Windows OCR 用）
    pub ocr_language: String,
    /// 本地 PP-OCRv5 识别语言包: "auto"(默认，遇低召回自动试韩文) / "zh_jp"(中英日) / "kr"(韩文)
    pub ocr_rec_lang: String,
    /// 放大倍数，0 表示自动
    pub upscale: f32,
    /// 把被折行的同一条弹幕/字幕拼回一句
    pub merge_lines: bool,
    /// 去掉 "昵称：" 前缀
    pub strip_prefix: bool,
    /// 去掉行尾点赞数
    pub strip_trailing_count: bool,
    /// 相邻重复行去重
    pub dedupe: bool,
    /// 复制成功后弹提示
    pub show_toast: bool,
    /// 全局开关
    pub paused: bool,
    /// 开机自启（HKCU Run）
    pub autostart: bool,
    /// 连取拼接模式
    pub concat_mode: bool,
    /// 后处理场景：general(默认保守) / oj_code / math_matrix / all
    pub post_mode: String,
    /// 保存上次框选截图到 last_capture.bmp（排查用，默认关闭）
    pub save_capture: bool,
    /// 识别后先打开预览编辑框，手动确认后再写入剪贴板（默认关闭）
    pub preview_before_copy: bool,
    /// 界面主题：system(跟随系统，默认) / light(浅色) / dark(深色)
    pub theme: String,

    // ---- 视觉 AI 回退 ----
    /// 兼容 OpenAI 格式的接口地址，如 https://open.bigmodel.cn/api/paas/v4
    pub ai_base_url: String,
    /// 模型名，如 glm-4v-flash / gpt-4o / qwen-vl-plus
    pub ai_model: String,
    /// 可选：图内翻译/文本翻译专用极速模型（留空则沿用 ai_model，如填 glm-4-flash / qwen-turbo）
    pub translate_model: String,
    /// 可选：图内翻译「自动翻译（滚停防抖）」模式（默认关闭）
    pub auto_translate: bool,
    /// 自动翻译滚停防抖等待毫秒数（400~3000，默认 900）
    pub auto_translate_delay_ms: u64,
    /// 图内翻译覆盖层字号偏好: "auto" / "auto-2" / "auto+2" / "11" / "14" / "16" / "19" / "22"
    pub overlay_font_size: String,
    /// 图内翻译是否注入术语表（glossary.txt）与短滚动上下文（<=160字，低 token 开销）
    pub context_inject: bool,
    /// API key，为空则不启用 AI 回退
    pub ai_api_key: String,
    /// 允许非本机地址使用明文 http://（例如局域网 Ollama；默认关闭以防 Key/截图明文泄露）
    pub allow_insecure_http: bool,
    /// 启动时自动在后台静默检查新版本（默认关闭，尊重纯离线隐私偏好）
    pub auto_check_update: bool,
    /// OCR 质量低于这个分数时调用 AI
    pub ai_fallback_score: f32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hotkey_pick: "Alt+Q".to_string(),
            drag_threshold: 8,
            suppress_menu: true,
            hotkey_toggle: "Alt+W".to_string(),
            hotkey_translate: "Alt+T".to_string(),
            engine: "paddle".to_string(),
            ocr_mode: "hybrid".to_string(),
            uia_first: true,
            ai_on_low_quality: true,
            ai_on_math_code: true,
            ai_on_suspicious: true,
            history_limit: 10,
            ocr_language: "zh-Hans-CN".to_string(),
            ocr_rec_lang: "auto".to_string(),
            upscale: 0.0,
            merge_lines: true,
            strip_prefix: true,
            strip_trailing_count: true,
            dedupe: true,
            show_toast: true,
            paused: false,
            autostart: false,
            concat_mode: false,
            post_mode: "general".to_string(),
            save_capture: false,
            preview_before_copy: false,
            theme: "system".to_string(),
            ai_base_url: "https://open.bigmodel.cn/api/paas/v4".to_string(),
            ai_model: "glm-4v-flash".to_string(),
            translate_model: String::new(),
            auto_translate: false,
            auto_translate_delay_ms: 900,
            overlay_font_size: "auto".to_string(),
            context_inject: true,
            ai_api_key: String::new(),
            allow_insecure_http: false,
            auto_check_update: false,
            ai_fallback_score: 0.85,
        }
    }
}

/// 是否处于真便携模式（COPYCAT_DATA_DIR 或 exe 同级/父级 CopyCat-data 下存在 portable.flag / CopyCat.portable）
pub fn is_portable_mode() -> bool {
    portable_data_dir().is_some()
}

fn portable_data_dir() -> Option<PathBuf> {
    if let Ok(v) = std::env::var("COPYCAT_DATA_DIR") {
        if !v.trim().is_empty() {
            return Some(PathBuf::from(v.trim()));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("portable.flag").exists() || dir.join("CopyCat.portable").exists() {
                return Some(dir.join("data"));
            }
            // 启动器真便携布局：CopyCat-data/app/CopyCat.exe + CopyCat-data/portable.flag
            if dir
                .file_name()
                .and_then(|s| s.to_str())
                .map(|n| n.eq_ignore_ascii_case("app"))
                .unwrap_or(false)
            {
                if let Some(parent) = dir.parent() {
                    if parent.join("portable.flag").exists()
                        || parent.join("CopyCat.portable").exists()
                    {
                        return Some(parent.join("data"));
                    }
                }
            }
        }
    }
    None
}

/// 数据目录：真便携模式下放在 COPYCAT_DATA_DIR 或 <portable_root>\data；否则 %APPDATA%\CopyCat
pub fn data_dir() -> PathBuf {
    if let Some(p) = portable_data_dir() {
        return p;
    }
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(base).join("CopyCat")
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.txt")
}

pub fn glossary_path() -> PathBuf {
    data_dir().join("glossary.txt")
}

pub fn ocr_prompt_path() -> PathBuf {
    data_dir().join("ocr_prompt.txt")
}

pub fn translate_prompt_path() -> PathBuf {
    data_dir().join("translate_prompt.txt")
}

/// 读取用户术语表原文（UTF-8，留空或不存在则返回空串）。
pub fn load_glossary_text() -> String {
    std::fs::read_to_string(glossary_path()).unwrap_or_default()
}

/// 保存用户术语表原文。
pub fn save_glossary_text(text: &str) {
    let p = glossary_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(p, text);
}

pub fn load_ocr_prompt_text() -> String {
    std::fs::read_to_string(ocr_prompt_path()).unwrap_or_default()
}

pub fn save_ocr_prompt_text(text: &str) {
    let p = ocr_prompt_path();
    if text.trim().is_empty() {
        let _ = std::fs::remove_file(p);
        return;
    }
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(p, text);
}

pub fn load_translate_prompt_text() -> String {
    std::fs::read_to_string(translate_prompt_path()).unwrap_or_default()
}

pub fn save_translate_prompt_text(text: &str) {
    let p = translate_prompt_path();
    if text.trim().is_empty() {
        let _ = std::fs::remove_file(p);
        return;
    }
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(p, text);
}

/// 解析有效术语表条目（跳过空行与 `#`/`;` 注释；最多 40 条，防 Token 膨胀）。
/// 每行支持 `原文=译文`（也可写 `->`）或仅写 `专有名词` 表示原样保留。
pub fn parse_glossary_entries(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with(';') {
            continue;
        }
        let pair = if let Some((k, v)) = t.split_once('=') {
            (k.trim(), v.trim())
        } else if let Some((k, v)) = t.split_once("->") {
            (k.trim(), v.trim())
        } else {
            (t, t)
        };
        if pair.0.is_empty() {
            continue;
        }
        let dst = if pair.1.is_empty() { pair.0 } else { pair.1 };
        out.push((pair.0.to_string(), dst.to_string()));
        if out.len() >= 40 {
            break;
        }
    }
    out
}

/// 旧版配置里 API Key 是明文 `ai_api_key = ...`：升级后首次启动自动改写成 DPAPI 密文。
pub fn migrate_legacy_plain_key() {
    let p = config_path();
    let Ok(txt) = std::fs::read_to_string(&p) else {
        return;
    };
    let mut has_plain = false;
    let mut has_enc = false;
    for line in txt.lines() {
        let l = line.trim_start();
        if l.starts_with('#') {
            continue;
        }
        if l.starts_with("ai_api_key_enc") {
            has_enc = true;
        } else if l.starts_with("ai_api_key")
            && l["ai_api_key".len()..].trim_start().starts_with('=')
        {
            has_plain = true;
        }
    }
    if has_plain && !has_enc {
        let c = Config::load();
        if !c.ai_api_key.trim().is_empty() {
            c.save();
            crate::core::log::log("config: ai_api_key migrated to DPAPI (encrypted)");
        }
    }
}

impl Config {
    pub fn load() -> Self {
        let mut c = Config::default();
        let p = config_path();
        if let Ok(txt) = std::fs::read_to_string(&p) {
            c.apply_str(&txt);
        }
        c
    }

    pub(crate) fn apply_str(&mut self, txt: &str) {
        let c = self;
        for raw in txt.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let k = k.trim();
            let v = v.trim();
            match k {
                "drag_threshold" => {
                    if let Ok(n) = v.parse::<i32>() {
                        c.drag_threshold = n.clamp(2, 64);
                    }
                }
                "suppress_menu" => c.suppress_menu = truthy(v),
                "hotkey_pick" => {
                    if !v.is_empty() {
                        c.hotkey_pick = v.to_string();
                    }
                }
                "hotkey_toggle" => {
                    if !v.is_empty() {
                        c.hotkey_toggle = v.to_string();
                    }
                }
                "hotkey_translate" => {
                    if !v.is_empty() {
                        c.hotkey_translate = v.to_string();
                    }
                }
                "engine" => {
                    let e = v.to_ascii_lowercase();
                    if e == "paddle" || e == "win" {
                        c.engine = e;
                    }
                }
                "ocr_language" => {
                    if !v.is_empty() {
                        c.ocr_language = v.to_string();
                    }
                }
                "ocr_rec_lang" => {
                    let m = v.to_ascii_lowercase();
                    if matches!(m.as_str(), "auto" | "zh_jp" | "kr") {
                        c.ocr_rec_lang = m;
                    }
                }
                "upscale" => {
                    if let Ok(n) = v.parse::<f32>() {
                        c.upscale = n.clamp(0.0, 6.0);
                    }
                }
                "merge_lines" => c.merge_lines = truthy(v),
                "strip_prefix" => c.strip_prefix = truthy(v),
                "strip_trailing_count" => c.strip_trailing_count = truthy(v),
                "dedupe" => c.dedupe = truthy(v),
                "show_toast" => c.show_toast = truthy(v),
                "paused" => c.paused = truthy(v),
                "autostart" => c.autostart = truthy(v),
                "concat_mode" => c.concat_mode = truthy(v),
                "post_mode" => {
                    let m = v.to_ascii_lowercase();
                    if matches!(m.as_str(), "general" | "oj_code" | "math_matrix" | "all") {
                        c.post_mode = m;
                    }
                }
                "save_capture" => c.save_capture = truthy(v),
                "preview_before_copy" => c.preview_before_copy = truthy(v),
                "theme" => {
                    let m = v.to_ascii_lowercase();
                    if matches!(m.as_str(), "light" | "dark" | "system") {
                        c.theme = m;
                    }
                }
                "ai_base_url" => {
                    if !v.is_empty() {
                        c.ai_base_url = v.to_string();
                    }
                }
                "ai_model" => {
                    if !v.is_empty() {
                        c.ai_model = v.to_string();
                    }
                }
                "translate_model" => {
                    c.translate_model = v.to_string();
                }
                "auto_translate" => c.auto_translate = truthy(v),
                "auto_translate_delay_ms" => {
                    if let Ok(n) = v.parse::<u64>() {
                        c.auto_translate_delay_ms = n.clamp(400, 3000);
                    }
                }
                "overlay_font_size" => {
                    let m = v.to_ascii_lowercase();
                    if matches!(
                        m.as_str(),
                        "auto" | "auto-2" | "auto+2" | "11" | "14" | "16" | "19" | "22"
                    ) {
                        c.overlay_font_size = m;
                    }
                }
                "context_inject" => c.context_inject = truthy(v),
                "ai_api_key" => c.ai_api_key = v.to_string(),
                "allow_insecure_http" => c.allow_insecure_http = truthy(v),
                "auto_check_update" => c.auto_check_update = truthy(v),
                "ai_api_key_enc" => match crate::core::secret::unprotect(v) {
                    Ok(k) => c.ai_api_key = k,
                    Err(e) => {
                        c.ai_api_key.clear();
                        crate::core::log::log(&format!("config: {e}"));
                    }
                },
                "ai_fallback_score" => {
                    if let Ok(n) = v.parse::<f32>() {
                        c.ai_fallback_score = n.clamp(0.0, 1.0);
                    }
                }
                "uia_first" => c.uia_first = truthy(v),
                "ocr_mode" => {
                    let m = v.to_ascii_lowercase();
                    if m == "local" || m == "ai" || m == "hybrid" {
                        c.ocr_mode = m;
                    }
                }
                "ai_on_low_quality" => c.ai_on_low_quality = truthy(v),
                "ai_on_math_code" => c.ai_on_math_code = truthy(v),
                "ai_on_suspicious" => c.ai_on_suspicious = truthy(v),
                "history_limit" => {
                    if let Ok(n) = v.parse::<usize>() {
                        c.history_limit = n.clamp(1, 50);
                    }
                }
                _ => {}
            }
        }
    }

    pub fn save(&self) {
        let p = config_path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut txt = String::new();
        txt.push_str("# CopyCat 配置 —— 改完保存，然后在托盘菜单点「重新加载配置」\n");
        txt.push_str("#\n");
        txt.push_str("# 【主要用法】按住 Alt 不放，用鼠标右键拖一个框，松开即复制\n");
        txt.push_str("# 普通右键（不按 Alt）完全不受影响\n");
        txt.push_str("#\n");
        txt.push_str("# 热键写法：修饰键+按键，用 + 连接\n");
        txt.push_str("#   修饰键：Alt / Ctrl / Shift / Win\n");
        txt.push_str("#   按键：字母、数字、F1~F12、` - = [ ] \\ ; ' , . /\n");
        txt.push_str("#   例：Alt+Q、Ctrl+Shift+X、Alt+`\n\n");
        txt.push_str(&format!("# 右键拖动多少像素才算划选（默认 8）\ndrag_threshold = {}\n", self.drag_threshold));
        txt.push_str(&format!("# 拖动结束时是否吞掉软件自带的右键菜单\nsuppress_menu = {}\n\n", b(self.suppress_menu)));
        txt.push_str(&format!("# 备用取字热键（默认 Alt+Q）：弹出框选遮罩，然后左键拖框\nhotkey_pick = {}\n", self.hotkey_pick));
        txt.push_str(&format!("# 暂停/恢复热键（默认 Alt+W）\nhotkey_toggle = {}\n", self.hotkey_toggle));
        txt.push_str(&format!("# 图内原位翻译热键（默认 Alt+T，不覆盖剪贴板）\nhotkey_translate = {}\n\n", self.hotkey_translate));
        txt.push_str("# 本地 OCR 引擎: paddle = PaddleOCR（更准，默认）；win = Windows OCR（更快）\n");
        txt.push_str(&format!("# 运行时按住 Shift 可临时强制用 paddle\nengine = {}\n\n", self.engine));
        txt.push_str("# 识别模式: local = 只用本地；ai = 纯 AI 识图；hybrid = 混合（默认）\n");
        txt.push_str(&format!("ocr_mode = {}\n", self.ocr_mode));
        txt.push_str(&format!("# 优先用 UI Automation 直接读界面/网页文字（拿不到再走 OCR）\nuia_first = {}\n", b(self.uia_first)));
        txt.push_str(&format!("# 后处理场景: general=通用(保守,默认) / oj_code=OJ代码 / math_matrix=教材C矩阵 / all=完整清洗(旧行为)\npost_mode = {}\n\n", self.post_mode));
        txt.push_str(&format!("# OCR 语言。简体中文 = zh-Hans-CN\nocr_language = {}\n", self.ocr_language));
        txt.push_str(&format!("# 本地 PP-OCRv5 识别语言包: auto=自动(中英日+韩文回退) / zh_jp=中英日 / kr=韩文\nocr_rec_lang = {}\n", self.ocr_rec_lang));
        txt.push_str(&format!("# 识别前放大倍数。0 = 自动（推荐）\nupscale = {}\n", self.upscale));
        txt.push_str(&format!("# 同一条弹幕被折成几行时，自动拼回完整一句\nmerge_lines = {}\n", b(self.merge_lines)));
        txt.push_str(&format!("# 去掉 \"昵称：\" 前缀\nstrip_prefix = {}\n", b(self.strip_prefix)));
        txt.push_str(&format!("# 去掉行尾的点赞数（如 \"1.2万\"）\nstrip_trailing_count = {}\n", b(self.strip_trailing_count)));
        txt.push_str(&format!("# 相邻重复的行只留一条\ndedupe = {}\n", b(self.dedupe)));
        txt.push_str(&format!("# 复制成功后弹个小提示\nshow_toast = {}\n", b(self.show_toast)));
        txt.push_str(&format!("# 启动时是否暂停\npaused = {}\n", b(self.paused)));
        txt.push_str(&format!("# 开机自启（登录后在托盘运行）\nautostart = {}\n", b(self.autostart)));
        txt.push_str(&format!("# 连取拼接模式\nconcat_mode = {}\n", b(self.concat_mode)));
        txt.push_str(&format!("# 保存上次框选截图到 last_capture.bmp（排查用，默认关）\nsave_capture = {}\n", b(self.save_capture)));
        txt.push_str(&format!("# 识别后先在主界面预览编辑，再手动复制（默认关）\npreview_before_copy = {}\n", b(self.preview_before_copy)));
        txt.push_str(&format!("# 界面主题: system=跟随系统 / light=浅色 / dark=深色\ntheme = {}\n\n", self.theme));
        txt.push_str("# ---- 识别历史 ----\n");
        txt.push_str(&format!("# 保留最近多少次识别结果（1~50，默认 10）\nhistory_limit = {}\n\n", self.history_limit));
        txt.push_str("# ---- 视觉 AI 回退（OCR 认不准时调用）----\n");
        txt.push_str("# 兼容 OpenAI 格式的接口，留空 api_key 则不启用\n");
        txt.push_str("# 智谱: https://open.bigmodel.cn/api/paas/v4   模型 glm-4v-flash\n");
        txt.push_str("# 通义: https://dashscope.aliyuncs.com/compatible-mode/v1   模型 qwen-vl-plus\n");
        txt.push_str("# OpenAI: https://api.openai.com/v1   模型 gpt-4o-mini\n");
        txt.push_str(&format!("ai_base_url = {}\n", self.ai_base_url));
        txt.push_str(&format!("ai_model = {}\n", self.ai_model));
        txt.push_str("# 可选：纯文本/图内翻译专用极速模型（留空沿用 ai_model；智谱建议 glm-4-flash，通义建议 qwen-turbo）\n");
        txt.push_str(&format!("translate_model = {}\n", self.translate_model));
        txt.push_str("# 可选：图内自动翻译（滚停防抖，先用 Alt+T 框定一次文献区后生效；默认关闭）\n");
        txt.push_str(&format!("auto_translate = {}\n", b(self.auto_translate)));
        txt.push_str(&format!("auto_translate_delay_ms = {}\n", self.auto_translate_delay_ms));
        txt.push_str(&format!("# 图内翻译覆盖字号: auto / auto-2 / auto+2 / 11 / 14 / 16 / 19 / 22\noverlay_font_size = {}\n", self.overlay_font_size));
        txt.push_str(&format!("# 图内翻译注入术语表 (glossary.txt) 与短滚动上下文 (<=160字)\ncontext_inject = {}\n", b(self.context_inject)));
        // API Key 不写明文：用 Windows DPAPI 加密后存 base64（只有当前 Windows 用户能解开）
        if self.ai_api_key.trim().is_empty() {
            txt.push_str("# API Key（留空 = 不启用 AI；填写后会自动用 DPAPI 加密保存）\nai_api_key_enc = \n");
        } else {
            match crate::core::secret::protect(self.ai_api_key.trim()) {
                Ok(enc) => txt.push_str(&format!(
                    "# API Key 已用 Windows DPAPI 加密（仅当前 Windows 用户可解密）\nai_api_key_enc = {}\n",
                    enc
                )),
                Err(e) => {
                    crate::core::log::log(&format!("protect api key failed: {e}"));
                    txt.push_str("# API Key 加密失败，未写入（请到设置里重新保存）\nai_api_key_enc = \n");
                }
            }
        }
        txt.push_str(&format!("# 允许非本机地址使用明文 http://（如局域网 Ollama；默认关闭以保护 Key 与截图）\nallow_insecure_http = {}\n", b(self.allow_insecure_http)));
        txt.push_str(&format!("# 启动时自动检查 GitHub Releases 新版本（默认关闭）\nauto_check_update = {}\n", b(self.auto_check_update)));
        txt.push_str(&format!("# OCR 质量低于这个分数就调 AI（0~1）\nai_fallback_score = {}\n\n", self.ai_fallback_score));
        txt.push_str("# 混合模式下具体什么时候调用 AI\n");
        txt.push_str(&format!("# 本地质量分低于 ai_fallback_score 时\nai_on_low_quality = {}\n", b(self.ai_on_low_quality)));
        txt.push_str(&format!("# 检测到数学公式/代码时\nai_on_math_code = {}\n", b(self.ai_on_math_code)));
        txt.push_str(&format!("# 本地结果可疑（乱码）时\nai_on_suspicious = {}\n", b(self.ai_on_suspicious)));
        let _ = std::fs::write(p, txt);
    }
}

fn b(v: bool) -> &'static str {
    if v {
        "true"
    } else {
        "false"
    }
}

fn truthy(v: &str) -> bool {
    matches!(
        v.to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on" | "y" | "t"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_str_clamps_and_ignores_legacy_keys() {
        let mut c = Config::default();
        c.apply_str(
            "# comment\n\
             hotkey_leftmode = Alt+L\n\
             drag_threshold = 999\n\
             history_limit = 0\n\
             post_mode = oj_code\n\
             ocr_mode = hybrid\n\
             ai_fallback_score = 1.7\n\
             suppress_menu = false\n\
             theme = dark\n\
             translate_model = glm-4-flash\n\
             auto_translate = true\n\
             auto_translate_delay_ms = 120\n\
             unknown_future_key = foo\n",
        );
        assert_eq!(c.drag_threshold, 64);
        assert_eq!(c.history_limit, 1);
        assert_eq!(c.post_mode, "oj_code");
        assert_eq!(c.ocr_mode, "hybrid");
        assert!((c.ai_fallback_score - 1.0).abs() < 1e-6);
        assert!(!c.suppress_menu);
        assert_eq!(c.theme, "dark");
        assert_eq!(c.translate_model, "glm-4-flash");
        assert!(c.auto_translate);
        assert_eq!(c.auto_translate_delay_ms, 400);
    }
}
