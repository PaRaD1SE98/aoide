// README 截图用：模拟 Tauri 接口，让真实的界面文件在普通浏览器里渲染。
// 语言取自 URL 参数 ?lang=en|zh|ja，设置页分区取自 ?section=。由 scripts/readme-images.ps1 注入到 ui/*.html 的副本中。
(() => {
  const params = new URLSearchParams(location.search);
  const lang = ["zh", "en", "ja"].includes(params.get("lang")) ? params.get("lang") : "en";
  const pick = (texts) => texts[lang];
  try {
    localStorage.setItem("aoide.section", params.get("section") || "hotkeys");
  } catch {}

  // 截图不要过渡动画（无头浏览器的虚拟时钟不推进动画，开关会停在半路）
  const style = document.createElement("style");
  style.textContent = "*, *::before, *::after { transition: none !important; animation: none !important; }";
  document.head.append(style);

  const models = [
    { id: "sense-voice", engine: "sense_voice", size_mb: 239, downloaded: true,
      note: ["推荐：中文更准、速度极快、不易幻觉（中英日韩粤）", "Recommended: accurate for Chinese, very fast, rarely hallucinates (zh/en/ja/ko/yue)", "おすすめ：中国語に強く、非常に高速で、幻覚が起きにくい（中英日韓粵）"] },
    { id: "sense-voice-yue", engine: "sense_voice", size_mb: 237, downloaded: false, note: ["粤语增强版", "Cantonese-tuned", "広東語強化版"] },
    { id: "large-v3-turbo", engine: "whisper", size_mb: 1620, downloaded: false, note: ["又快又准", "Fast and accurate", "速くて正確"] },
  ];

  const settings = {
    config: {
      ui_language: lang, hotkey: "right alt", revise_hotkey: "right alt+space", revise_stop_hotkey: "right alt",
      cancel_hotkey: "esc", translate_hotkey: "right alt+t", translate_language: "English",
      speech_source: "local", speech_api: "", speech_api_key: "", speech_api_model: "",
      model: "sense-voice", model_dir: "", language: lang, max_duration: 120, min_duration: 3,
      device: "gpu", mute_while_recording: true, polish: true, llm_sources: ["claude", "codex", "api"],
      claude_model: "sonnet", codex_model: "", antigravity_model: "",
      polish_api: "https://api.openai.com/v1", polish_api_key: "sk-example", polish_model: "gpt-4o-mini",
      polish_no_think: true, polish_min_chars: 5, polish_min_seconds: 1, polish_repeat_seconds: 5, screen_context: false,
      style_prompt: "", polish_prompt: "", revise_prompt: "", insert_prompt: "", translate_prompt: "",
      insert_smart: true, insert_min_seconds: 0, insert_min_chars: 0, vocab_enabled: true, learn_from_edits: true, vocab_max_terms: 300, auto_check_updates: true,
    },
    models,
    default_model_dir: "C:\\Users\\you\\AppData\\Local\\Aoide\\models",
    log_dir: "C:\\Users\\you\\AppData\\Roaming\\Aoide",
    autostart: true,
    version: "0.7.1",
    platform: "windows",
    system_language: lang,
    cli_installed: ["claude", "codex"],
    llm_cooldowns: [],
    defaults: {
      ui_language: "auto", hotkey: "right alt", revise_hotkey: "right alt+space", revise_stop_hotkey: "right alt",
      cancel_hotkey: "esc", translate_hotkey: "right alt+t", translate_language: "English",
      speech_source: "local", speech_api: "", speech_api_key: "", speech_api_model: "",
      model: "sense-voice", model_dir: "", language: "auto", max_duration: 120, min_duration: 3,
      device: "gpu", mute_while_recording: true, polish: true, llm_sources: ["api"],
      claude_model: "sonnet", codex_model: "", antigravity_model: "",
      polish_api: "", polish_api_key: "", polish_model: "",
      polish_no_think: true, polish_min_chars: 5, polish_min_seconds: 1, polish_repeat_seconds: 5, screen_context: false,
      style_prompt: "", polish_prompt: "", revise_prompt: "", insert_prompt: "", translate_prompt: "",
      insert_smart: true, insert_min_seconds: 0, insert_min_chars: 0, vocab_enabled: true, learn_from_edits: true, vocab_max_terms: 300, auto_check_updates: true,
    },
    default_style_prompt: "…",
    default_polish_prompt: "…",
    default_translate_prompt: "…",
    default_revise_prompt: "…",
    default_insert_prompt: "…",
  };

  const result = pick({
    zh: { title: "没有检测到输入框，识别结果如下",
          text: "下周的发布计划调整如下：\n1. 周二完成安装包的最终测试\n2. 周三发布到 GitHub Releases\n3. 周四在社区发布更新说明" },
    en: { title: "No input box detected. Here is the transcript",
          text: "Here's the plan for next week's release:\n1. Finish final installer testing on Tuesday\n2. Publish to GitHub Releases on Wednesday\n3. Post the release notes to the community on Thursday" },
    ja: { title: "入力欄が見つからないため、認識結果をここに表示します",
          text: "来週のリリース予定は次のとおりです：\n1. 火曜日にインストーラーの最終テストを終える\n2. 水曜日に GitHub Releases で公開する\n3. 木曜日にコミュニティでリリースノートを告知する" },
  });

  const vocab = [
    { id: 3, text: "Aoide", manual: true, heard: [{ text: pick({ zh: "奥伊德", en: "Aida", ja: "あおいで" }), fixes: 0, keeps: 0, manual: true }], last_seen: 0 },
    { id: 2, text: pick({ zh: "林汐", en: "Siobhan", ja: "詩織" }), manual: false,
      heard: [{ text: pick({ zh: "林希", en: "Shivon", ja: "志織" }), fixes: 2, keeps: 0, manual: false }], last_seen: 0 },
    { id: 1, text: "SenseVoice", manual: true, heard: [], last_seen: 0 },
  ];
  const responses = {
    get_settings: settings,
    get_llm_cooldowns: () => settings.llm_cooldowns,
    clear_llm_cooldown: ({ source } = {}) => {
      settings.llm_cooldowns = settings.llm_cooldowns.filter((c) => source && c.source !== source);
      return settings.llm_cooldowns;
    },
    list_models: models,
    get_ui_language: lang,
    get_result: result,
    get_vocab: vocab,
  };
  window.__TAURI__ = {
    core: { invoke: async (cmd, args) => (typeof responses[cmd] === "function" ? responses[cmd](args) : (responses[cmd] ?? null)) },
    event: { listen: async () => {} },
    dialog: { open: async () => null },
    window: { getCurrentWindow: () => ({ onCloseRequested: async () => {} }) },
  };
})();
