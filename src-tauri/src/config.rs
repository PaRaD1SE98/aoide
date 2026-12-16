//! 配置：默认值、读写、数据目录

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// LLM 的调用方式（按优先顺序排列在 Config::llm_sources 里）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LlmSource {
    Claude,
    Codex,
    Antigravity,
    Api,
}

impl LlmSource {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "antigravity" => Some(Self::Antigravity),
            "api" => Some(Self::Api),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::Api => "api",
        }
    }

    /// 面向用户的名称（通知、日志）
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
            Self::Api => crate::i18n::tr("OpenAI 格式 API", "OpenAI-compatible API", "OpenAI 互換 API"),
        }
    }

    pub fn cli_tool(self) -> Option<crate::cli::Tool> {
        match self {
            Self::Claude => Some(crate::cli::Tool::Claude),
            Self::Codex => Some(crate::cli::Tool::Codex),
            Self::Antigravity => Some(crate::cli::Tool::Antigravity),
            Self::Api => None,
        }
    }

    /// 能不能附带屏幕截图（Antigravity 的打印模式只收文字）
    pub fn takes_images(self) -> bool {
        self != Self::Antigravity
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    /// 界面语言：auto（跟随系统）/ zh / en / ja
    pub ui_language: String,
    /// 开始/停止录音（单击触发）
    pub hotkey: String,
    /// 开始语音修订；写成「主快捷键+某键」表示按住主快捷键再按该键
    pub revise_hotkey: String,
    /// 结束语音修订；与主快捷键相同时合并为单击逻辑
    pub revise_stop_hotkey: String,
    /// 取消本次任务（录音或识别中）；只在任务进行中拦截该键
    pub cancel_hotkey: String,
    /// 开始语音翻译（说完后用 LLM 翻译成 translate_language 再输出）；写法同 revise_hotkey，用主快捷键结束
    pub translate_hotkey: String,
    /// 翻译的目标语言（任意语言名称，原样填进翻译提示词）
    pub translate_language: String,
    /// 语音识别方式：local（本地模型）/ api（OpenAI 格式的语音识别 API，见 speech_api.rs）
    pub speech_source: String,
    /// 语音识别 API 的地址，如 https://api.openai.com/v1
    pub speech_api: String,
    pub speech_api_key: String,
    pub speech_api_model: String,
    /// 本地模型 id，见 models::MODELS
    pub model: String,
    /// 模型目录；留空用默认目录
    pub model_dir: String,
    /// 识别语言；auto 为自动检测
    pub language: String,
    /// 单次录音最长秒数
    pub max_duration: u32,
    /// 短于此秒数的录音用静音补齐到该长度再识别
    pub min_duration: u32,
    /// gpu / cpu（仅 whisper 模型；SenseVoice 固定用 CPU）
    pub device: String,
    /// 录音期间静音其他程序的声音，结束后恢复
    pub mute_while_recording: bool,
    /// 默认麦克风是蓝牙耳机时，改用电脑内置的麦克风录音，耳机不切到通话模式（仅 macOS）
    pub builtin_mic_for_bluetooth: bool,
    /// 启用 LLM 润色（没配置 LLM 时自动跳过）
    pub polish: bool,
    /// LLM 调用方式的优先顺序（按从前到后依次尝试，前一个受限或失败时自动切换到下一个）：
    /// "api" 为 OpenAI 格式 API；"claude" / "codex" / "antigravity" 为本机的命令行工具，
    /// 用它们已登录的账号（订阅额度），不按 token 另外计费（见 cli.rs）
    pub llm_sources: Vec<String>,
    /// 用 Claude Code 时的模型（--model，如 sonnet、haiku）；留空用它的默认模型。
    /// 评测里 sonnet 调低思考强度后和 haiku 一样快，而 haiku 润色时会擅自翻译（见 vocab_eval.rs）
    pub claude_model: String,
    /// 用 Codex 时的模型（--model）；留空用它的默认模型
    pub codex_model: String,
    /// 用 Antigravity 时的模型（--model，可用的见 agy models）；留空用它的默认模型
    pub antigravity_model: String,
    /// OpenAI 格式 API base，如 https://api.openai.com/v1
    pub polish_api: String,
    pub polish_api_key: String,
    pub polish_model: String,
    /// 让模型不思考或尽量少思考，降低延迟：API 用 reasoning_effort 等参数，命令行工具把思考强度调到最低
    pub polish_no_think: bool,
    /// 短于此字符数（去空格）跳过润色直接输出
    pub polish_min_chars: usize,
    /// 录音短于此秒数跳过润色直接输出
    pub polish_min_seconds: u32,
    /// 连续短语音：上一次短语音出结果后这么多秒内又说了一句短语音，这次也交给 LLM（0 = 关闭，见 controller.rs）
    pub polish_repeat_seconds: u32,
    /// 屏幕上下文：开始录音时截取前台窗口，连同转写结果发给 LLM（见 screen.rs）
    pub screen_context: bool,
    /// 光标前后已有文字时，用 LLM 把口述内容接进光标处
    pub insert_smart: bool,
    /// 录音短于此秒数时不走 LLM 插入，直接粘贴转写结果
    pub insert_min_seconds: u32,
    /// 转写结果短于此字符数（去空格）时不走 LLM 插入，直接粘贴
    pub insert_min_chars: usize,
    /// 用词库帮助识别：识别结果里可能说到的词条附进 LLM 的提示词，由 LLM 结合上下文判断（需要配置 LLM，见 vocab.rs）；
    /// whisper 模型和语音识别 API 还会把词条放进初始提示
    pub vocab_enabled: bool,
    /// 用户手动改正识别结果时，把改对的专有名词、术语静默存入词库（需要配置 LLM，见 learn.rs）
    pub learn_from_edits: bool,
    /// 自动学到的词条数上限：超出时删掉分数最低的（用得少、很久没用到的），手动添加的不删（见 vocab.rs）
    pub vocab_max_terms: u32,
    /// 定期检查新版本（发现后通知，由用户一键更新）
    pub auto_check_updates: bool,
    /// 自定义输出风格提示词（润色、插入、修订、翻译共用的排版和措辞规则）；留空使用内置提示词
    pub style_prompt: String,
    /// 自定义润色提示词，{text} 为转写结果；留空使用内置提示词
    pub polish_prompt: String,
    /// 自定义修订提示词，{original} 为选中原文、{instruction} 为修改意见；留空使用内置提示词
    pub revise_prompt: String,
    /// 自定义插入提示词（光标前后已有文字时使用），{before} / {after} 为光标前后文字、{text} 为转写结果；留空使用内置
    pub insert_prompt: String,
    /// 自定义翻译提示词，{language} 为目标语言、{text} 为转写结果；留空使用内置
    pub translate_prompt: String,
}

/// 默认的主快捷键：选一个紧挨空格、大拇指够得着、平时又很少单独按的键。
/// 美式等键盘：右 Alt（macOS 上是右 Option）。日文键盘（JIS）上往往没有这两个键：
/// Windows 用空格右边的「変換」（输入日文时变换候选都按空格，很少单独按它；「カタカナ ひらがな」「半角/全角」
/// 在日文输入法下常常没有松开事件，判断不了单击）；macOS 用右 Command（「かな」「英数」切换输入法，用得太多）
fn default_hotkey() -> &'static str {
    match (cfg!(target_os = "macos"), crate::platform::jis_keyboard()) {
        (false, false) => "right alt",
        (false, true) => "convert",
        (true, false) => "right option",
        (true, true) => "right command",
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            ui_language: "auto".into(),
            hotkey: default_hotkey().into(),
            revise_hotkey: format!("{}+space", default_hotkey()),
            revise_stop_hotkey: default_hotkey().into(),
            cancel_hotkey: "esc".into(),
            translate_hotkey: format!("{}+t", default_hotkey()),
            translate_language: "English".into(),
            speech_source: "local".into(),
            speech_api: String::new(),
            speech_api_key: String::new(),
            speech_api_model: String::new(),
            model: "sense-voice".into(),
            model_dir: String::new(),
            language: "auto".into(),
            max_duration: 120,
            min_duration: 3,
            device: "gpu".into(),
            mute_while_recording: true,
            builtin_mic_for_bluetooth: true,
            polish: true,
            polish_api: String::new(),
            polish_api_key: String::new(),
            polish_model: String::new(),
            llm_sources: vec!["api".into()],
            claude_model: "sonnet".into(),
            codex_model: String::new(),
            antigravity_model: String::new(),
            polish_no_think: true,
            polish_min_chars: 5,
            polish_min_seconds: 1,
            polish_repeat_seconds: 5,
            screen_context: false,
            insert_smart: true,
            insert_min_seconds: 0,
            insert_min_chars: 0,
            vocab_enabled: true,
            learn_from_edits: true,
            vocab_max_terms: 300,
            auto_check_updates: true,
            style_prompt: String::new(),
            polish_prompt: String::new(),
            revise_prompt: String::new(),
            insert_prompt: String::new(),
            translate_prompt: String::new(),
        }
    }
}

fn env_dir(var: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// macOS：~/Library 下的子目录
#[cfg(target_os = "macos")]
fn library_dir(sub: &str) -> PathBuf {
    env_dir("HOME").join("Library").join(sub).join("Aoide")
}

/// 配置和日志：%APPDATA%\Aoide；macOS：~/Library/Application Support/Aoide
pub fn data_dir() -> PathBuf {
    #[cfg(windows)]
    return env_dir("APPDATA").join("Aoide");
    #[cfg(target_os = "macos")]
    return library_dir("Application Support");
}

/// 日志：数据目录下的 logs（%APPDATA%\Aoide\logs；macOS：~/Library/Application Support/Aoide/logs）。
/// 设置页「配置与日志」打开的是数据目录，日志放在里面才找得到
pub fn log_dir() -> PathBuf {
    data_dir().join("logs")
}

/// 启动时准备日志目录：把旧版本放在数据目录根下的日志搬进来，并把进程的工作目录设到这里。
/// 有些第三方组件会往「当前目录」写文件（比如注入到所有 Vulkan 程序里的游戏叠加层），
/// 工作目录默认是启动位置（安装目录、桌面……），设到日志目录后这些文件也只会落在这里
pub fn prepare_log_dir() {
    let dir = log_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    // 旧版本的日志：Windows 放在数据目录根下，macOS 放在 ~/Library/Logs/Aoide
    #[cfg(target_os = "macos")]
    let old_dirs = [data_dir(), library_dir("Logs")];
    #[cfg(not(target_os = "macos"))]
    let old_dirs = [data_dir()];
    for old in &old_dirs {
        let Ok(entries) = std::fs::read_dir(old) else { continue };
        for e in entries.flatten() {
            let path = e.path();
            if path.is_file() && path.extension().is_some_and(|x| x == "log") {
                let _ = std::fs::rename(&path, dir.join(e.file_name()));
            }
        }
    }
    #[cfg(target_os = "macos")]
    let _ = std::fs::remove_dir(library_dir("Logs")); // 只在空目录时删除
    let _ = std::env::set_current_dir(&dir);
}

/// 默认模型目录：%LOCALAPPDATA%\Aoide\models（模型体积大，不放漫游目录）；
/// macOS：~/Library/Application Support/Aoide/models
pub fn default_model_dir() -> PathBuf {
    #[cfg(windows)]
    return env_dir("LOCALAPPDATA").join("Aoide").join("models");
    #[cfg(target_os = "macos")]
    return data_dir().join("models");
}

fn config_file() -> PathBuf {
    data_dir().join("config.json")
}

impl Config {
    /// 按优先顺序返回已启用且合法的调用方式（去重）
    pub fn llm_sources(&self) -> Vec<LlmSource> {
        let mut out = Vec::new();
        for s in &self.llm_sources {
            if let Some(src) = LlmSource::parse(s) {
                if !out.contains(&src) {
                    out.push(src);
                }
            }
        }
        out
    }

    /// 按优先顺序返回当前可以尝试的调用方式：去掉了还没填 API 地址的 api
    pub fn runnable_llm_sources(&self) -> Vec<LlmSource> {
        self.llm_sources()
            .into_iter()
            .filter(|&s| s != LlmSource::Api || !self.polish_api.trim().is_empty())
            .collect()
    }

    /// 清理未知或重复的调用方式，保持优先顺序
    pub fn normalize_llm_sources(&mut self) {
        self.llm_sources = self.llm_sources().into_iter().map(|s| s.id().to_string()).collect();
    }

    /// LLM 配置好了没有：优先列表里至少有一条可用的调用方式（命令行工具，或填了 API 地址的 API）
    pub fn llm_ready(&self) -> bool {
        !self.runnable_llm_sources().is_empty()
    }

    /// 是否有至少一条可用调用方式支持屏幕截图
    pub fn llm_takes_images(&self) -> bool {
        self.runnable_llm_sources().into_iter().any(LlmSource::takes_images)
    }

    pub(crate) fn from_json(raw: Option<&str>) -> Self {
        let Some(raw) = raw else {
            return Self::default();
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
            return Self::default();
        };
        let mut cfg: Config = serde_json::from_value(value.clone()).unwrap_or_default();
        // 旧版配置只有一个 llm_source 字符串：升级时迁移为单元素列表，不擅自启用用户没选过的路线
        if value.get("llm_sources").is_none() {
            if let Some(old) = value.get("llm_source").and_then(|v| v.as_str()) {
                let migrated = LlmSource::parse(old).unwrap_or(LlmSource::Api);
                cfg.llm_sources = vec![migrated.id().into()];
            }
        }
        cfg.normalize_llm_sources();
        // 旧版（Python）用 cuda 表示 GPU
        if cfg.device != "cpu" {
            cfg.device = "gpu".into();
        }
        cfg
    }

    pub fn load() -> Self {
        Self::from_json(std::fs::read_to_string(config_file()).ok().as_deref())
    }

    pub fn save(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(data_dir())?;
        let json = serde_json::to_string_pretty(self).expect("config is serializable");
        std::fs::write(config_file(), json)
    }

    pub fn model_dir(&self) -> PathBuf {
        if self.model_dir.trim().is_empty() {
            default_model_dir()
        } else {
            PathBuf::from(self.model_dir.trim())
        }
    }

    pub fn use_gpu(&self) -> bool {
        self.device != "cpu"
    }

    /// 用语音识别 API 而不是本地模型
    pub fn speech_via_api(&self) -> bool {
        self.speech_source == "api"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_llm_source() {
        let cfg = Config::from_json(Some(r#"{"llm_source": "claude", "polish_api": "https://example.com/v1"}"#));
        assert_eq!(cfg.llm_sources(), [LlmSource::Claude]);
        assert!(cfg.llm_ready());

        // 未知值退回 api（与旧版行为一致）
        let cfg = Config::from_json(Some(r#"{"llm_source": "unknown"}"#));
        assert_eq!(cfg.llm_sources(), [LlmSource::Api]);
        assert!(!cfg.llm_ready());
    }

    #[test]
    fn preserves_explicit_llm_sources_and_normalizes() {
        // 显式置空时不再回读旧字段
        let cfg = Config::from_json(Some(r#"{"llm_source": "claude", "llm_sources": []}"#));
        assert!(cfg.llm_sources().is_empty());
        assert!(!cfg.llm_ready());

        // 去重并过滤非法项
        let cfg = Config::from_json(Some(r#"{"llm_sources": ["claude", "bogus", "codex", "claude", "api"]}"#));
        assert_eq!(cfg.llm_sources(), [LlmSource::Claude, LlmSource::Codex, LlmSource::Api]);
        // polish_api 未填时 api 不算可运行路线
        assert_eq!(cfg.runnable_llm_sources(), [LlmSource::Claude, LlmSource::Codex]);
    }

    #[test]
    fn checks_image_capability_across_routes() {
        let mut cfg = Config::default();
        cfg.llm_sources = vec!["antigravity".into()];
        assert!(!cfg.llm_takes_images());

        cfg.llm_sources = vec!["antigravity".into(), "claude".into()];
        assert!(cfg.llm_takes_images());

        // api 未配置时不算支持图片的可用路线
        cfg.llm_sources = vec!["antigravity".into(), "api".into()];
        assert!(!cfg.llm_takes_images());
        cfg.polish_api = "https://api.openai.com/v1".into();
        assert!(cfg.llm_takes_images());
    }
}
