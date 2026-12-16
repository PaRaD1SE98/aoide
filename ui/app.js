const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
const clone = (v) => JSON.parse(JSON.stringify(v));

let saved;   // 已生效的 { config, autostart }
let state;   // 界面上的 { config, autostart }
let models = [];
let defaultModelDir = "";
// 本机装了哪些能调用 LLM 的命令行工具（"claude"、"codex"、"antigravity"）
let cliInstalled = [];
// 当前仍在冷却中的 LLM 调用路线
let llmCooldowns = [];
const ALL_ROUTES = ["claude", "codex", "antigravity", "api"];
const CLI_META = {
  claude: { name: "Claude Code", cmd: "claude" },
  codex: { name: "Codex", cmd: "codex" },
  antigravity: { name: "Antigravity CLI", cmd: "agy" },
};
const expandedRoutes = new Set();
let downloading = null;
let systemLanguage = "zh";
let defaultPrompts = {};
let defaults = null; // 默认值 { config, autostart }
let translateLanguage = { set() {} }; // 翻译目标语言的选择框（bind 时创建）

// === 恢复默认 ===
const getValue = (key) => (key === "autostart" ? state.autostart : state.config[key]);
const defaultValue = (key) => (key === "autostart" ? defaults.autostart : defaults.config[key]);
const isDefault = (key) => JSON.stringify(getValue(key)) === JSON.stringify(defaultValue(key));

/** 卡片里的控件对应哪些配置项 */
function cardKeys(card) {
  const keys = new Set();
  card.querySelectorAll("[data-key]").forEach((el) => keys.add(el.dataset.key));
  card.querySelectorAll("[data-keys]").forEach((el) => keys.add(el.dataset.keys));
  card.querySelectorAll("[data-prompt]").forEach((el) => keys.add(el.dataset.prompt));
  if (card.querySelector("#autostart")) keys.add("autostart");
  return [...keys];
}

function resetKeys(keys) {
  const { model_dir: dirBefore, ui_language: langBefore } = state.config;
  for (const key of keys) {
    if (key === "autostart") state.autostart = defaults.autostart;
    else state.config[key] = clone(defaults.config[key]);
  }
  render();
  if (state.config.ui_language !== langBefore) applyLanguage();
  if (state.config.model_dir !== dirBefore) refreshModels();
  scheduleSave();
}

/** 给每张有设置项的卡片加一个 ↺ 按钮 */
function setupResetButtons() {
  document.querySelectorAll(".card").forEach((card) => {
    const keys = cardKeys(card);
    const control = card.querySelector(".control");
    if (!keys.length || !control) return;
    const btn = document.createElement("button");
    btn.className = "btn icon-btn reset-btn";
    btn.innerHTML = "&#xE7A7;";
    btn.dataset.i18nTitle = "btn.resetItem";
    btn.title = t("btn.resetItem");
    btn.dataset.resetKeys = keys.join(",");
    btn.addEventListener("click", () => resetKeys(keys));
    control.append(btn);
  });
}

function updateResetButtons() {
  if (!defaults) return;
  document.querySelectorAll(".reset-btn").forEach((b) => {
    b.classList.toggle("is-default", b.dataset.resetKeys.split(",").every(isDefault));
  });
}

/** 界面语言设置（auto / zh / en）→ 实际语言 */
const resolveLang = (setting) => (["zh", "en", "ja"].includes(setting) ? setting : systemLanguage);

// === 快捷键显示 ===
const KEY_LABELS = {
  ctrl: "Ctrl", alt: "Alt", shift: "Shift", windows: "Win", esc: "Esc", space: "Space",
  option: "Option", command: "Command", fn: "fn", convert: "変換", nonconvert: "無変換",
  enter: "Enter", tab: "Tab", backspace: "Backspace", delete: "Delete", insert: "Insert",
  home: "Home", end: "End", "page up": "PgUp", "page down": "PgDn", "caps lock": "Caps Lock",
  "print screen": "PrtSc", "scroll lock": "Scroll Lock", pause: "Pause", menu: "Menu",
  up: "↑", down: "↓", left: "←", right: "→",
  // 日文键盘上没有通用名字的键（快捷键里存的是键码）：
  // Windows 识别为日文键盘时的「英数」「ひらがな」「半角/全角」
  vk0xf0: "英数", vk0xf2: "ひらがな", vk0xf3: "半角/全角", vk0xf4: "半角/全角",
  // 日文键盘被 Windows 当成英文键盘（101/102 键）时，「無変換」和 Apple 键盘的「英数」变成这两个键码
  vk0xeb: "無変換", vk0xe9: "英数",
  // macOS 的 JIS 键盘（见 macos/keycode.rs：没有对应虚拟键码的键是 0x1000 + 键码）
  vk0x1066: "英数", vk0x1068: "かな",
};

function keyLabel(k) {
  if (PLATFORM === "macos" && k === "ctrl") return "Control";
  if (KEY_LABELS[k]) return KEY_LABELS[k];
  return k.replace(/\b\w/g, (c) => c.toUpperCase()).replace("Windows", "Win");
}

function renderKeys(el, text) {
  el.replaceChildren(...text.split("+").filter(Boolean).map((k) => {
    const kbd = document.createElement("kbd");
    kbd.textContent = keyLabel(k.trim());
    return kbd;
  }));
}

// === 渲染 ===
function formatSize(mb) {
  return mb >= 1000 ? `${(mb / 1024).toFixed(1)} GB` : `${mb} MB`;
}

function renderModels() {
  const sel = $("model");
  sel.replaceChildren(...["sense_voice", "whisper"].map((engine) => {
    const group = document.createElement("optgroup");
    group.label = t(`engine.${engine}`);
    group.append(...models.filter((m) => m.engine === engine).map((m) => {
      const o = document.createElement("option");
      o.value = m.id;
      o.textContent = `${m.id}${m.downloaded ? "  ✓" : ""}`;
      return o;
    }));
    return group;
  }));
  sel.value = state.config.model;
  renderModelStatus();
}

function renderModelStatus() {
  const m = models.find((x) => x.id === state.config.model);
  if (!m) return;
  const parts = [t(m.downloaded ? "model.downloaded" : "model.notDownloaded"), formatSize(m.size_mb)];
  const note = m.note[["zh", "en", "ja"].indexOf(LANG)];
  if (note) parts.push(note);
  $("model-desc").textContent = parts.join(" · ");
  $("download-btn").hidden = m.downloaded || downloading !== null;

  // SenseVoice 固定在 CPU 上运行（速度已足够快），没有可选的，整项隐藏；Whisper 才显示
  const cpuOnly = m.engine === "sense_voice";
  $("device-seg").closest(".card").hidden = cpuOnly;
  $("device-seg").classList.toggle("disabled", cpuOnly);
  $("device-seg").querySelectorAll("button").forEach((b) =>
    b.classList.toggle("on", b.dataset.value === (cpuOnly ? "cpu" : state.config.device)));
  $("device-desc").textContent = t(cpuOnly ? "device.cpuOnly" : "device.gpu");
}

/** 识别方式：只显示本地模型或 API 的设置；刷新 LLM 调用方式列表 */
function renderSource() {
  const api = state.config.speech_source === "api";
  $("pane-speech").dataset.source = api ? "api" : "local";
  $("source-desc").textContent = t(api ? "source.apiDesc" : "source.localDesc");
  renderLlmRoutes();
}

function normalizeRoutes(list) {
  const out = [];
  for (const id of list ?? []) {
    if (ALL_ROUTES.includes(id) && !out.includes(id)) out.push(id);
  }
  return out;
}

function urlHost(raw) {
  const s = (raw || "").trim();
  if (!s) return "";
  try {
    return new URL(s).host;
  } catch {
    return "";
  }
}

function renderLlmRoutes() {
  const container = $("llm-routes");
  if (!container || !state) return;
  const c = state.config;
  const enabled = normalizeRoutes(c.llm_sources);
  const disabled = ALL_ROUTES.filter((id) => !enabled.includes(id));
  const order = [...enabled, ...disabled];

  // 仅在顺序变化时重排节点，避免输入模型名或 API 地址时丢失焦点
  const currentIds = [...container.children].map((el) => el.dataset.route);
  if (currentIds.join(",") !== order.join(",")) {
    for (const id of order) {
      const card = container.querySelector(`.route-card[data-route="${id}"]`);
      if (card) container.append(card);
    }
  }

  for (const id of order) {
    const card = container.querySelector(`.route-card[data-route="${id}"]`);
    if (!card) continue;
    const idx = enabled.indexOf(id);
    const isOn = idx !== -1;
    const isExpanded = expandedRoutes.has(id);

    card.classList.toggle("disabled", !isOn);
    card.classList.toggle("rank-first", idx === 0);
    card.classList.toggle("expanded", isExpanded);
    card.querySelector(".route-head").draggable = isOn && enabled.length > 1;
    card.querySelector(".route-rank").textContent = isOn ? String(idx + 1) : "·";
    card.querySelector(".route-enable").checked = isOn;
    card.querySelector(".route-up").disabled = !isOn || idx === 0;
    card.querySelector(".route-down").disabled = !isOn || idx === enabled.length - 1;
    card.querySelector(".route-body").hidden = !isExpanded;

    const summary = card.querySelector(".route-summary");
    const warn = card.querySelector(".route-warn");
    const desc = card.querySelector(".route-desc");

    if (id === "api") {
      const model = (c.polish_model || "").trim();
      const host = urlHost(c.polish_api);
      const label = [model, host].filter(Boolean).join(" · ");
      summary.textContent = label;
      summary.hidden = !label;

      const emptyUrl = !(c.polish_api || "").trim();
      warn.textContent = t("llmRoute.notConfigured");
      warn.hidden = !(isOn && emptyUrl);
      desc.textContent = t(isOn && emptyUrl ? "llmRoute.apiMissing" : "llmSource.apiDesc");
      desc.classList.toggle("is-warn", isOn && emptyUrl);
    } else {
      const model = (c[`${id}_model`] || "").trim();
      summary.textContent = model || (isOn ? t("llmRoute.defaultModel") : "");
      summary.hidden = !summary.textContent;

      const missing = !cliInstalled.includes(id);
      warn.textContent = t("llmRoute.notInstalled");
      warn.hidden = !missing;
      desc.textContent = t(isOn && missing ? "llmSource.missing" : `llmSource.${id}Desc`, CLI_META[id]);
      desc.classList.toggle("is-warn", isOn && missing);
    }

    const cdRow = card.querySelector(".route-cooldown");
    const cd = isOn ? llmCooldowns.find((x) => x.source === id) : null;
    if (cd) {
      const time = cd.remaining_secs >= 60
        ? t("llmRoute.timeMin", { n: Math.ceil(cd.remaining_secs / 60) })
        : t("llmRoute.timeSec", { n: cd.remaining_secs });
      card.querySelector(".route-cooldown-text").textContent = t("llmRoute.cooldown", { time, reason: cd.reason });
      cdRow.hidden = false;
    } else {
      cdRow.hidden = true;
    }
  }
}

async function refreshCooldowns() {
  try {
    const list = await invoke("get_llm_cooldowns");
    if (Array.isArray(list)) {
      llmCooldowns = list;
      renderLlmRoutes();
    }
  } catch {}
}

function render() {
  const c = state.config;
  document.querySelectorAll("[data-keys]").forEach((el) => renderKeys(el, c[el.dataset.keys]));
  document.querySelectorAll("input[data-key], select[data-key]").forEach((el) => {
    if (el.type === "checkbox") el.checked = !!c[el.dataset.key];
    else el.value = c[el.dataset.key] ?? "";
  });
  document.querySelectorAll(".segmented[data-key]").forEach((seg) => {
    seg.querySelectorAll("button").forEach((b) => b.classList.toggle("on", b.dataset.value === c[seg.dataset.key]));
  });
  $("autostart").checked = state.autostart;
  document.querySelectorAll("textarea[data-prompt]").forEach((el) => {
    el.value = c[el.dataset.prompt] || defaultPrompts[el.dataset.prompt];
  });
  $("model-dir").placeholder = defaultModelDir;
  translateLanguage.set(c.translate_language);
  renderModels();
  renderSource();
  updateResetButtons();
}

// === 自动保存：改动即生效 ===
// 开关、下拉框、快捷键等立即保存；文本框停止输入片刻后（或失去焦点时）保存
const TYPING_DELAY = 500;
let saveTimer = null;
let saving = Promise.resolve(true);

function scheduleSave(delay = 0) {
  updateResetButtons();
  clearTimeout(saveTimer);
  saveTimer = setTimeout(() => save(), delay);
}

/** 保存当前设置；校验失败时提示原因并返回 false（界面保留输入，便于修改） */
function save() {
  clearTimeout(saveTimer);
  saveTimer = null;
  saving = saving.then(async () => {
    if (JSON.stringify(state) === JSON.stringify(saved)) return true;
    const next = clone(state);
    try {
      await invoke("save_settings", { config: next.config, autostart: next.autostart });
      saved = next;
      refreshCooldowns();
      return true;
    } catch (e) {
      toast(String(e), true);
      return false;
    }
  });
  return saving;
}

let toastTimer;
function toast(msg, isError = false) {
  const el = $("toast");
  el.textContent = msg;
  el.classList.toggle("error", isError);
  el.classList.add("show");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove("show"), isError ? 5000 : 2500);
}

/** 切换界面语言：静态文字 + 动态生成的文字一起刷新（选择后立即预览，保存后托盘和通知也跟着换） */
function applyLanguage() {
  applyI18n(resolveLang(state.config.ui_language));
  renderModels();
  renderSource();
  translateLanguage.set(state.config.translate_language); // 语言名按新的界面语言显示
  renderVocab();
  renderPermissions();
  setUpdateStatus(updateStatus.key, updateStatus.vars, updateStatus.cls);
  updateResetButtons();
}

// === 分区导航 ===
function showPane(name) {
  if (!document.getElementById(`pane-${name}`)) name = "hotkeys";
  document.querySelectorAll(".pane").forEach((p) => (p.hidden = p.id !== `pane-${name}`));
  document.querySelectorAll(".nav-item").forEach((n) => n.classList.toggle("active", n.dataset.section === name));
  $("content").scrollTop = 0;
  if (name === "llm") refreshCooldowns();
  try {
    localStorage.setItem("aoide.section", name);
  } catch {}
}

function initNav() {
  document.querySelectorAll(".nav-item").forEach((n) => n.addEventListener("click", () => showPane(n.dataset.section)));
  let last = "hotkeys";
  try {
    last = localStorage.getItem("aoide.section") || last;
  } catch {}
  showPane(last);
}

// === 词库 ===
let vocab = [];

async function loadVocab() {
  vocab = await invoke("get_vocab");
  renderVocab();
}

function el(tag, props = {}, ...children) {
  const e = Object.assign(document.createElement(tag), props);
  e.append(...children);
  return e;
}

// === 设置页里的按键 ===
// 有的电脑上设置窗口在前台时，键盘钩子收不到按键，由 Raw Input 补上（见 win/hook.rs），但它拦不住按键，
// 按键照样送到页面：录制快捷键时按的键不应触发页面里的操作；单独按下再松开 Alt（默认的主快捷键是右 Alt）
// 会让窗口进入菜单模式、吞掉下一个按键。（Alt+空格弹出的窗口菜单页面拦不住，见 win/mod.rs）
let capturing = false;

function suppressKey(e) {
  if (capturing || e.code === "AltLeft" || e.code === "AltRight") e.preventDefault();
}

window.addEventListener("keydown", suppressKey, true);
window.addEventListener("keyup", suppressKey, true);

// === 系统权限（macOS）：缺少时在页面顶部列出，授权后自动消失 ===
const PERMISSIONS = [
  { kind: "accessibility", icon: "&#xE765;" },
  { kind: "microphone", icon: "&#xE720;" },
  { kind: "screen", icon: "&#xE7B3;" },
];
let permissions = null;

function renderPermissions() {
  if (!permissions) return;
  const granted = (kind) =>
    kind === "microphone" ? permissions.microphone === "granted" : kind === "screen" ? permissions.screen_recording : permissions.accessibility;
  const missing = PERMISSIONS.filter(({ kind }) => !granted(kind));
  $("perm").hidden = missing.length === 0;
  $("perm-list").replaceChildren(...missing.map(({ kind, icon }) => {
    // 麦克风还没问过：点按钮弹出系统对话框；其余情况只能去系统设置里打开
    const ask = kind === "microphone" && permissions.microphone === "undetermined";
    const desc = kind === "microphone" && permissions.microphone === "denied" ? "perm.microphone.denied" : `perm.${kind}.desc`;
    const btn = el("button", { className: "btn accent", textContent: t(ask ? "perm.allow" : "perm.openSettings") });
    btn.addEventListener("click", () => invoke("request_permission", { kind }).then(refreshPermissions));
    return el("div", { className: "card" },
      el("span", { className: "ico", innerHTML: icon }),
      el("div", { className: "text" },
        el("div", { className: "title", textContent: t(`perm.${kind}.title`) }),
        el("div", { className: "desc", textContent: t(desc) })),
      el("div", { className: "control" }, btn));
  }));
}

async function refreshPermissions() {
  const p = await invoke("get_permissions");
  if (JSON.stringify(p) === JSON.stringify(permissions)) return;
  permissions = p;
  renderPermissions();
}

function renderVocab() {
  const q = $("vocab-search").value.trim().toLowerCase();
  const match = (e) => !q || e.text.toLowerCase().includes(q) || e.heard.some((h) => h.text.toLowerCase().includes(q));
  const list = [...vocab].sort((a, b) => Math.max(b.id / 1000, b.last_seen) - Math.max(a.id / 1000, a.last_seen)).filter(match);
  $("vocab-count").textContent = vocab.length ? t("vocab.count", { n: vocab.length }) : "";
  $("vocab-empty").hidden = list.length > 0;
  $("vocab-empty").textContent = vocab.length ? t("vocab.noMatch") : t("vocab.empty");
  $("vocab-list").replaceChildren(...list.map((e) => {
    const chips = e.heard.length
      ? e.heard.map((h) => {
          const remove = el("button", { innerHTML: "&#xE711;", title: t("vocab.removeVariant") });
          remove.addEventListener("click", () => invoke("remove_vocab_heard", { id: e.id, text: h.text }).then(loadVocab));
          const times = h.fixes >= 2 ? el("span", { className: "times", textContent: " " + t("vocab.times", { n: h.fixes }) }) : "";
          return el("span", { className: "chip" }, h.text, times, remove);
        })
      : [el("span", { className: "desc", textContent: t("vocab.noVariants") })];
    const del = el("button", { className: "btn icon-btn", innerHTML: "&#xE74D;", title: t("vocab.delete") });
    del.addEventListener("click", () => invoke("remove_vocab", { id: e.id }).then(loadVocab));
    return el("div", { className: "card vocab-entry" },
      el("span", { className: "ico", innerHTML: e.manual ? "&#xE70F;" : "&#xE945;" }),
      el("div", { className: "text" },
        el("div", { className: "title" }, e.text, el("span", { className: "badge", textContent: t(e.manual ? "vocab.manual" : "vocab.learned") })),
        el("div", { className: "chips" }, ...chips)),
      el("div", { className: "control" }, del));
  }));
}

async function addVocab() {
  const term = $("vocab-term").value.trim();
  const heard = $("vocab-heard").value.split(/[,，、;；]/).map((s) => s.trim()).filter(Boolean);
  try {
    await invoke("add_vocab", { term, heard });
    $("vocab-term").value = "";
    $("vocab-heard").value = "";
    $("vocab-term").focus();
    await loadVocab();
  } catch (e) {
    toast(String(e), true);
  }
}

// === 更新 ===
let update = null; // 已知的新版本 { version, notes, url }
let updateStatus = { key: "update.current" };

function setUpdateStatus(key, vars = {}, cls = "") {
  updateStatus = { key, vars, cls };
  const el = $("update-status");
  el.textContent = t(key, { version: $("about-version").textContent, ...vars });
  el.className = "desc " + cls;
}

function renderUpdate() {
  const busy = !$("update-progress").hidden;
  $("update-install").hidden = !update || busy;
  $("update-notes").hidden = !update;
  $("update-check").hidden = !!update || busy;
  if (update && !busy) setUpdateStatus("update.available", { version: update.version }, "available");
}

async function checkUpdate() {
  $("update-check").disabled = true;
  setUpdateStatus("update.checking");
  try {
    update = await invoke("check_update");
    if (!update) setUpdateStatus("update.upToDate");
  } catch (e) {
    setUpdateStatus("update.failed", { error: String(e) }, "error");
  } finally {
    $("update-check").disabled = false;
    renderUpdate();
  }
}

async function installUpdate() {
  $("update-progress").hidden = false;
  $("update-bar").style.width = "0";
  setUpdateStatus("update.downloading");
  renderUpdate();
  try {
    await invoke("install_update"); // 成功时安装程序会结束本进程
  } catch (e) {
    $("update-progress").hidden = true;
    setUpdateStatus("update.failed", { error: String(e) }, "error");
    renderUpdate();
  }
}

// === 交互 ===
let modelDirTimer;
async function refreshModels() {
  models = await invoke("list_models", { modelDir: state.config.model_dir });
  renderModels();
}

function bind() {
  const isTyping = (el) => el.tagName === "TEXTAREA" || (el.tagName === "INPUT" && el.type !== "checkbox");
  document.querySelectorAll("input[data-key], select[data-key]").forEach((el) => {
    if (isTyping(el)) el.addEventListener("change", () => save());
    el.addEventListener("input", () => {
      const key = el.dataset.key;
      if (el.type === "checkbox") state.config[key] = el.checked;
      else if (el.dataset.type === "int") state.config[key] = Math.max(0, parseInt(el.value, 10) || 0);
      else state.config[key] = el.value;
      if (key === "model") renderModelStatus();
      if (key === "ui_language") applyLanguage();
      if (["claude_model", "codex_model", "antigravity_model", "polish_api", "polish_model"].includes(key)) renderLlmRoutes();
      if (key === "model_dir") {
        clearTimeout(modelDirTimer);
        modelDirTimer = setTimeout(refreshModels, 400);
      }
      scheduleSave(isTyping(el) ? TYPING_DELAY : 0);
    });
  });

  $("llm-routes-reset").addEventListener("click", () => resetKeys(["llm_sources"]));

  let dragRoute = null;
  document.querySelectorAll("#llm-routes .route-card").forEach((card) => {
    const id = card.dataset.route;
    const head = card.querySelector(".route-head");

    const toggleExpand = () => {
      if (expandedRoutes.has(id)) expandedRoutes.delete(id);
      else expandedRoutes.add(id);
      renderLlmRoutes();
    };

    head.addEventListener("click", (e) => {
      if (e.target.closest(".control") || e.target.closest(".route-cooldown")) return;
      toggleExpand();
    });
    card.querySelector(".route-expand").addEventListener("click", toggleExpand);

    card.querySelector(".route-enable").addEventListener("change", (e) => {
      const list = normalizeRoutes(state.config.llm_sources);
      if (e.target.checked) {
        if (!list.includes(id)) list.push(id);
        if (id === "api" && !(state.config.polish_api || "").trim()) expandedRoutes.add("api");
      } else {
        const idx = list.indexOf(id);
        if (idx !== -1) list.splice(idx, 1);
      }
      state.config.llm_sources = list;
      renderLlmRoutes();
      scheduleSave();
    });

    const move = (delta) => {
      const list = normalizeRoutes(state.config.llm_sources);
      const idx = list.indexOf(id);
      const target = idx + delta;
      if (idx === -1 || target < 0 || target >= list.length) return;
      [list[idx], list[target]] = [list[target], list[idx]];
      state.config.llm_sources = list;
      renderLlmRoutes();
      scheduleSave();
    };
    card.querySelector(".route-up").addEventListener("click", () => move(-1));
    card.querySelector(".route-down").addEventListener("click", () => move(1));

    card.querySelector(".route-resume").addEventListener("click", async () => {
      const list = await invoke("clear_llm_cooldown", { source: id }).catch(() => null);
      if (Array.isArray(list)) {
        llmCooldowns = list;
        renderLlmRoutes();
      }
    });

    head.addEventListener("dragstart", (e) => {
      if (!head.draggable) return;
      dragRoute = id;
      card.classList.add("dragging");
      e.dataTransfer.effectAllowed = "move";
      e.dataTransfer.setData("text/plain", id);
    });
    head.addEventListener("dragend", () => {
      dragRoute = null;
      document.querySelectorAll("#llm-routes .route-card").forEach((c) => c.classList.remove("dragging", "drag-over"));
    });
    card.addEventListener("dragover", (e) => {
      if (!dragRoute || dragRoute === id) return;
      if (!normalizeRoutes(state.config.llm_sources).includes(id)) return;
      e.preventDefault();
      e.dataTransfer.dropEffect = "move";
      card.classList.add("drag-over");
    });
    card.addEventListener("dragleave", (e) => {
      if (!card.contains(e.relatedTarget)) card.classList.remove("drag-over");
    });
    card.addEventListener("drop", (e) => {
      card.classList.remove("drag-over");
      if (!dragRoute || dragRoute === id) return;
      const list = normalizeRoutes(state.config.llm_sources);
      const from = list.indexOf(dragRoute);
      const to = list.indexOf(id);
      if (from === -1 || to === -1) return;
      e.preventDefault();
      list.splice(from, 1);
      list.splice(to, 0, dragRoute);
      state.config.llm_sources = list;
      renderLlmRoutes();
      scheduleSave();
    });
  });

  window.addEventListener("focus", refreshCooldowns);

  document.querySelectorAll(".segmented[data-key]").forEach((seg) => {
    seg.addEventListener("click", (e) => {
      const b = e.target.closest("button");
      if (!b) return;
      state.config[seg.dataset.key] = b.dataset.value;
      render();
      scheduleSave();
    });
  });

  // 提示词：与内置相同或清空时存为空字符串，表示跟随内置提示词
  document.querySelectorAll("textarea[data-prompt]").forEach((el) => {
    el.addEventListener("input", () => {
      const key = el.dataset.prompt;
      const v = el.value;
      state.config[key] = v.trim() === "" || v === defaultPrompts[key] ? "" : v;
      scheduleSave(TYPING_DELAY);
    });
    el.addEventListener("change", () => save());
  });

  // 翻译目标语言：从列表选或直接填写（见 langpick.js）
  translateLanguage = languagePicker($("translate-language"), $("translate-language-list"), {
    onPick: (language) => {
      state.config.translate_language = language;
      scheduleSave();
    },
  });
  translateLanguage.set(state.config.translate_language);
  // 在语音翻译的小窗里换了语言：同步到界面和已保存的状态
  listen("translate-language-changed", ({ payload }) => {
    state.config.translate_language = payload;
    saved.config.translate_language = payload;
    translateLanguage.set(payload);
    updateResetButtons();
  });

  $("update-check").addEventListener("click", checkUpdate);
  $("update-install").addEventListener("click", installUpdate);
  $("update-notes").addEventListener("click", () => update && invoke("open_url", { url: update.url }));
  listen("update-available", ({ payload }) => {
    update = payload;
    renderUpdate();
  });
  listen("update-progress", ({ payload }) => {
    const { done, total } = payload;
    if (total) {
      const pct = Math.floor((done / total) * 100);
      $("update-bar").style.width = `${pct}%`;
      setUpdateStatus("update.downloadingPct", { pct });
    }
  });
  listen("update-installing", () => {
    $("update-bar").style.width = "100%";
    setUpdateStatus("update.installing");
  });

  $("vocab-add-btn").addEventListener("click", addVocab);
  for (const id of ["vocab-term", "vocab-heard"]) {
    $(id).addEventListener("keydown", (e) => e.key === "Enter" && addVocab());
  }
  $("vocab-search").addEventListener("input", renderVocab);
  listen("vocab-changed", loadVocab);

  $("autostart").addEventListener("input", (e) => {
    state.autostart = e.target.checked;
    scheduleSave();
  });

  document.querySelectorAll("[data-capture]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const key = btn.dataset.capture;
      document.querySelectorAll("[data-capture]").forEach((b) => (b.disabled = true));
      btn.classList.add("capturing");
      btn.textContent = t("btn.capturing");
      capturing = true;
      try {
        const combo = await invoke("capture_hotkey").catch((e) => {
          toast(String(e), true);
          return null;
        });
        if (combo) {
          // 冲突等原因保存失败时退回原来的快捷键，界面与实际生效的保持一致
          const before = state.config[key];
          state.config[key] = combo;
          render();
          if (!(await save())) {
            state.config[key] = before;
            render();
          }
        }
      } finally {
        capturing = false;
        btn.classList.remove("capturing");
        btn.textContent = t("btn.change");
        document.querySelectorAll("[data-capture]").forEach((b) => (b.disabled = false));
      }
    });
  });

  $("download-btn").addEventListener("click", async () => {
    try {
      await invoke("download_model", { id: state.config.model, modelDir: state.config.model_dir });
      downloading = state.config.model;
      $("download-row").hidden = false;
      $("download-text").textContent = t("download.running", { id: downloading });
      $("download-pct").textContent = "";
      $("download-bar").style.width = "0";
      renderModelStatus();
    } catch (e) {
      toast(String(e), true);
    }
  });

  $("cancel-btn").addEventListener("click", () => invoke("cancel_download"));

  $("browse-btn").addEventListener("click", async () => {
    const dir = await window.__TAURI__.dialog.open({ directory: true, defaultPath: state.config.model_dir || defaultModelDir });
    if (typeof dir === "string") {
      state.config.model_dir = dir;
      render();
      refreshModels();
      scheduleSave();
    }
  });

  $("open-models-btn").addEventListener("click", () => invoke("open_folder", { path: state.config.model_dir }));
  $("open-logs-btn").addEventListener("click", () => invoke("open_folder", { path: $("log-dir").textContent }));

  document.querySelectorAll("[data-url]").forEach((b) =>
    b.addEventListener("click", () => invoke("open_url", { url: b.dataset.url })));
  $("licenses-btn").addEventListener("click", () => invoke("open_licenses").catch((e) => toast(String(e), true)));

  document.querySelectorAll(".reveal-btn").forEach((b) => b.addEventListener("click", () => {
    const input = $(b.dataset.target);
    input.type = input.type === "password" ? "text" : "password";
  }));

  // 关闭窗口前把还在等待的输入保存掉
  window.__TAURI__.window.getCurrentWindow().onCloseRequested(async () => {
    if (saveTimer !== null) await save();
    else await saving;
  });

  listen("download-progress", ({ payload }) => {
    const { done, total } = payload;
    const pct = total ? Math.floor((done / total) * 100) : 0;
    $("download-bar").style.width = `${pct}%`;
    $("download-pct").textContent = total
      ? `${formatSize(Math.round(done / 1048576))} / ${formatSize(Math.round(total / 1048576))} · ${pct}%`
      : formatSize(Math.round(done / 1048576));
  });

  listen("download-finished", async ({ payload }) => {
    downloading = null;
    $("download-row").hidden = true;
    if (payload.error) toast(t("download.failed", { id: payload.id, error: payload.error }), true);
    else toast(t("download.done", { id: payload.id }));
    await refreshModels();
  });
}

async function init() {
  const s = await invoke("get_settings");
  $("version").textContent = s.version;
  $("about-version").textContent = s.version;
  $("log-dir").textContent = s.log_dir;
  models = s.models;
  defaultModelDir = s.default_model_dir;
  cliInstalled = s.cli_installed ?? [];
  llmCooldowns = s.llm_cooldowns ?? [];
  systemLanguage = s.system_language;
  PLATFORM = s.platform;
  // 蓝牙耳机改用内置麦克风：只在 macOS 上实现
  $("builtin-mic-card").hidden = PLATFORM !== "macos";
  defaultPrompts = {
    style_prompt: s.default_style_prompt,
    polish_prompt: s.default_polish_prompt,
    translate_prompt: s.default_translate_prompt,
    revise_prompt: s.default_revise_prompt,
    insert_prompt: s.default_insert_prompt,
  };
  defaults = { config: s.defaults, autostart: false };
  state = { config: s.config, autostart: s.autostart };
  state.config.llm_sources = normalizeRoutes(state.config.llm_sources);
  if (state.config.llm_sources.includes("api") && !(state.config.polish_api || "").trim()) {
    expandedRoutes.add("api");
  }
  saved = clone(state);
  setupResetButtons();
  initNav();
  applyI18n(resolveLang(state.config.ui_language));
  render();
  bind();
  update = await invoke("get_update");
  setUpdateStatus("update.current");
  renderUpdate();
  await refreshPermissions();
  // 用户去系统设置里授权后，这里自动更新
  if (PLATFORM === "macos") setInterval(refreshPermissions, 1500);
  await loadVocab();
}

init().catch((e) => toast(String(e), true));
