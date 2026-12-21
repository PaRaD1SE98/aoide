//! 通过本机的命令行工具调用 LLM：Claude Code（claude）、Codex（codex）或 Antigravity（agy）
//!
//! 和 OpenAI 格式 API（llm.rs 的 Api）并列的另一条路：用的是这些工具已登录的账号（订阅额度），不按 token 另外计费。
//! 做法参考 T3 Code 整理语音转写的方式：每次请求起一个子进程，提示词从标准输入送进去，
//! 关掉工具、钩子、MCP、会话保存，思考强度调到最低，只要它输出文字。
//!
//! - 从标准输出逐行读事件（JSON），一拿到结果就返回，不等进程自己退出：进程收尾还要一秒左右
//! - 参数里不放多行文字：Windows 上经 npm 安装的命令是 .cmd，参数里不能有换行。输出风格等说明和任务一起放进标准输入
//! - 工作目录用应用数据目录下的空文件夹，不会读到某个项目的说明文件
//! - 命令不在 PATH 里时再到常见的安装位置找（macOS 上从访达启动的应用拿不到终端里的 PATH）
//! - 环境变量每次起进程时重新取（见 environment）：用户改了以后不用重启 Aoide，更新后自动重启也不会沿用旧的
//! - Antigravity 启动要 3 秒左右，所以开始录音时先把进程起好等着（见 warm），录完直接把提示词送进去

use crate::config::Config;
use crate::screen::Shot;
use base64::Engine;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

/// 一次请求最多等多久
const TIMEOUT: Duration = Duration::from_secs(45);
/// Antigravity 等得更短：服务端没有容量（503）时它不报错，自己不声不响地重试好几分钟，
/// 不如早点放弃，让这次口述按没润色的输出
const ANTIGRAVITY_TIMEOUT: Duration = Duration::from_secs(20);
/// 预热的进程最多留多久
const WARM_MAX_AGE: Duration = Duration::from_secs(600);
/// 一次语音输入最多两次请求（词库检查 + 润色 / 插入 / 翻译 / 修订）
const WARM_COUNT: usize = 2;

/// Claude Code 的 system 提示词（替换掉它默认的编程助手提示词）；具体要做什么都在标准输入的消息里
const CLAUDE_SYSTEM: &str = "You are a text-processing function inside a voice typing app. Follow the instructions in the message exactly and output only the text they ask for.";

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tool {
    Claude,
    Codex,
    Antigravity,
}

impl Tool {
    fn command(self) -> &'static str {
        match self {
            Tool::Claude => "claude",
            Tool::Codex => "codex",
            Tool::Antigravity => "agy",
        }
    }

    /// 能不能附带截图（Antigravity 的打印模式只收文字）
    pub fn takes_images(self) -> bool {
        self != Tool::Antigravity
    }

    fn name(self) -> &'static str {
        match self {
            Tool::Claude => "Claude Code",
            Tool::Codex => "Codex",
            Tool::Antigravity => "Antigravity",
        }
    }
}

/// 常见的安装位置（PATH 里找不到时用，也加进子进程的 PATH：npm 装的命令还要找 node）
fn extra_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    if let Some(home) = &home {
        dirs.push(home.join(".local").join("bin"));
        dirs.push(home.join(".bun").join("bin"));
        dirs.push(home.join(".npm-global").join("bin"));
        dirs.push(home.join(".claude").join("local"));
    }
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            dirs.push(local.join("Programs").join("OpenAI").join("Codex").join("bin"));
            dirs.push(local.join("Microsoft").join("WinGet").join("Links"));
            dirs.push(local.join("agy").join("bin"));
        }
        if let Some(roaming) = std::env::var_os("APPDATA").map(PathBuf::from) {
            dirs.push(roaming.join("npm"));
        }
    } else {
        dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    }
    dirs
}

/// 子进程用的环境变量：系统里现在的值；取不到时用本进程的
fn environment() -> Vec<(OsString, OsString)> {
    crate::platform::current_environment().unwrap_or_else(|| std::env::vars_os().collect())
}

/// 子进程用的 PATH：env 里的 PATH 加上常见的安装位置
fn search_path(env: &[(OsString, OsString)]) -> Vec<PathBuf> {
    // Windows 上这个变量一般写作 Path
    let path = env.iter().find(|(name, _)| if cfg!(windows) { name.eq_ignore_ascii_case("PATH") } else { name == "PATH" });
    let mut dirs: Vec<PathBuf> = path.map(|(_, p)| std::env::split_paths(p).collect()).unwrap_or_default();
    for d in extra_dirs() {
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    dirs
}

/// 在 dirs 里找命令；Windows 上依次试 .exe、.cmd、.bat
fn locate(command: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let names: Vec<String> = if cfg!(windows) { ["exe", "cmd", "bat"].iter().map(|ext| format!("{command}.{ext}")).collect() } else { vec![command.to_string()] };
    dirs.iter().flat_map(|d| names.iter().map(move |n| d.join(n))).find(|p| p.is_file())
}

/// 命令行工具装了没有（设置页用来提示）
pub fn installed(tool: Tool) -> bool {
    locate(tool.command(), &search_path(&environment())).is_some()
}

/// 用命令行工具跑一次请求，返回模型输出的文字。system 是附加的说明（输出风格），和 prompt 一起放进消息；
/// screen 是屏幕上下文的截图，带着它失败时去掉再试一次
pub fn ask(tool: Tool, system: Option<&str>, prompt: &str, screen: Option<&Shot>, cfg: &Config) -> Result<String, String> {
    let started = Instant::now();
    let message = match system {
        Some(s) => format!("{s}\n\n{prompt}"),
        None => prompt.to_string(),
    };
    let mut result = run(tool, &message, screen, cfg);
    if let (Err(e), Some(_)) = (&result, screen) {
        // 额度用完、未登录、超时等与截图无关的错误不再白等一次重跑，直接把错误交给上层切换备用路线
        if crate::llm::classify_error(None, e) == crate::llm::FailureKind::Other {
            log::info!("{} request with the screenshot failed, retrying without it: {e}", tool.name());
            result = run(tool, &message, None, cfg);
        }
    }
    match &result {
        Ok(_) => log::info!("{} answered in {:?}", tool.name(), started.elapsed()),
        Err(e) => log::warn!("{} request failed after {:?}: {e}", tool.name(), started.elapsed()),
    }
    result
}

/// 预热好、等着输入的进程（只有 Antigravity 用）
struct Warm {
    child: Child,
    /// 起这个进程时用的参数：设置改了就不能再用
    key: String,
    spawned: Instant,
}

static WARM: Mutex<Vec<Warm>> = Mutex::new(Vec::new());

/// Antigravity 的参数。提示词不放参数里（-p= 留空），从标准输入按 stream-json 送
fn antigravity_args(cfg: &Config) -> Vec<String> {
    let mut args: Vec<String> = ["-p=", "--input-format", "stream-json", "--output-format", "stream-json", "--disable-slash-commands"].map(String::from).to_vec();
    let model = cfg.antigravity_model.trim();
    if !model.is_empty() {
        args.extend(["--model".to_string(), model.to_string()]);
    }
    if cfg.polish_no_think {
        args.extend(["--effort".to_string(), "low".to_string()]);
    }
    args
}

/// 开始录音时调用：当前首选路线是 Antigravity 时先把进程起好。它启动要 3 秒左右，录音的时间正好用来等
pub fn warm(cfg: &Config) {
    if crate::llm::preferred_source(cfg) != Some(crate::config::LlmSource::Antigravity) {
        return;
    }
    let cfg = cfg.clone();
    std::thread::spawn(move || {
        let key = antigravity_args(&cfg).join(" ");
        let mut warm = WARM.lock().unwrap();
        // 设置改过的、放太久的、已经退出的都不要
        warm.retain_mut(|w| {
            let keep = w.key == key && w.spawned.elapsed() < WARM_MAX_AGE && matches!(w.child.try_wait(), Ok(None));
            if !keep {
                let _ = w.child.kill();
                let _ = w.child.wait();
            }
            keep
        });
        while warm.len() < WARM_COUNT {
            match spawn(Tool::Antigravity, None, &cfg) {
                Ok((child, _)) => warm.push(Warm { child, key: key.clone(), spawned: Instant::now() }),
                Err(e) => {
                    log::warn!("Antigravity warm-up failed: {e}");
                    break;
                }
            }
        }
    });
}

/// 一次语音输入处理完时调用：没用上的预热进程不留着
pub fn cool() {
    for mut w in WARM.lock().unwrap().drain(..) {
        let _ = w.child.kill();
        let _ = w.child.wait();
    }
}

/// 取一个预热好的进程（参数要和现在的设置一致，进程还活着）
fn take_warm(cfg: &Config) -> Option<Child> {
    let key = antigravity_args(cfg).join(" ");
    let mut warm = WARM.lock().unwrap();
    while !warm.is_empty() {
        let mut w = warm.remove(0);
        if w.key == key && w.spawned.elapsed() < WARM_MAX_AGE && matches!(w.child.try_wait(), Ok(None)) {
            return Some(w.child);
        }
        let _ = w.child.kill();
        let _ = w.child.wait();
    }
    None
}

fn run(tool: Tool, message: &str, screen: Option<&Shot>, cfg: &Config) -> Result<String, String> {
    let (mut child, stdin) = match (tool == Tool::Antigravity).then(|| take_warm(cfg)).flatten() {
        Some(child) => {
            log::info!("Antigravity: using a warmed-up process");
            (child, antigravity_message(message))
        }
        None => spawn(tool, Some((message, screen)), cfg)?,
    };
    let answer = wait_for_answer(tool, &mut child, stdin);
    // 结果已经拿到（或已经放弃）：不等它自己收尾
    let _ = child.kill();
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    answer
}

/// Antigravity 的 stream-json 输入：一行一条用户消息，只收文字
fn antigravity_message(message: &str) -> Vec<u8> {
    let line = json!({ "event": "user", "message": { "role": "user", "content": [{ "type": "text", "text": message }] } });
    format!("{line}\n").into_bytes()
}

/// 起子进程，返回它和要写进标准输入的内容。request 为 None 是预热（只有 Antigravity：参数里不含提示词）
fn spawn(tool: Tool, request: Option<(&str, Option<&Shot>)>, cfg: &Config) -> Result<(Child, Vec<u8>), String> {
    let (message, screen) = request.unwrap_or(("", None));
    let env = environment();
    let dirs = search_path(&env);
    let Some(binary) = locate(tool.command(), &dirs) else {
        return Err(crate::trf!(
            "没有找到 {} 命令：请先安装 {} 并登录",
            "The {} command was not found: install {} and sign in first",
            "{} コマンドが見つかりません。先に {} をインストールしてログインしてください",
            tool.command(),
            tool.name()
        ));
    };
    let work = crate::config::data_dir().join("cli");
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;

    let mut command = Command::new(&binary);
    command.current_dir(&work).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    command.env_clear().envs(env);
    if let Ok(path) = std::env::join_paths(&dirs) {
        command.env("PATH", path);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW：不闪出控制台窗口
        command.creation_flags(0x0800_0000);
    }
    let stdin = match tool {
        Tool::Claude => claude_args(&mut command, message, screen, &work, cfg)?,
        Tool::Codex => codex_args(&mut command, message, screen, &work, cfg)?,
        Tool::Antigravity => {
            command.args(antigravity_args(cfg));
            antigravity_message(message)
        }
    };
    let child = command.spawn().map_err(|e| format!("{}: {e}", binary.display()))?;
    Ok((child, stdin))
}

/// Claude Code 的参数；返回要写进标准输入的内容（stream-json 格式的一条用户消息，可带截图）
fn claude_args(command: &mut Command, message: &str, screen: Option<&Shot>, work: &Path, cfg: &Config) -> Result<Vec<u8>, String> {
    // 设置写进文件再传路径：JSON 里的引号经 .cmd 传参容易出问题
    let mut settings = json!({ "disableAllHooks": true });
    if cfg.polish_no_think {
        settings["alwaysThinkingEnabled"] = json!(false);
    }
    let settings_file = work.join("claude-settings.json");
    std::fs::write(&settings_file, settings.to_string()).map_err(|e| e.to_string())?;

    command.args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"]);
    command.args(["--tools", "", "--disable-slash-commands", "--no-session-persistence", "--strict-mcp-config"]);
    command.args(["--permission-mode", "dontAsk", "--system-prompt", CLAUDE_SYSTEM]);
    command.arg("--settings").arg(&settings_file);
    let model = cfg.claude_model.trim();
    if !model.is_empty() {
        command.args(["--model", model]);
    }
    if cfg.polish_no_think {
        command.args(["--effort", "low"]);
    }

    let mut content = vec![json!({ "type": "text", "text": message })];
    if let Some(shot) = screen {
        let data = base64::engine::general_purpose::STANDARD.encode(shot.jpeg());
        content.push(json!({ "type": "image", "source": { "type": "base64", "media_type": "image/jpeg", "data": data } }));
    }
    let line = json!({ "type": "user", "message": { "role": "user", "content": content } });
    Ok(format!("{line}\n").into_bytes())
}

/// Codex 的参数；返回要写进标准输入的内容（提示词本身）。截图存成文件用 --image 传
fn codex_args(command: &mut Command, message: &str, screen: Option<&Shot>, work: &Path, cfg: &Config) -> Result<Vec<u8>, String> {
    command.args(["exec", "--json", "--ephemeral", "--skip-git-repo-check", "-s", "read-only"]);
    command.args(["--config", "features.hooks=false", "--config", "mcp_servers={}"]);
    let model = cfg.codex_model.trim();
    if !model.is_empty() {
        command.args(["--model", model]);
    }
    if cfg.polish_no_think {
        command.args(["--config", "model_reasoning_effort=low"]);
    }
    if let Some(shot) = screen {
        let image = work.join("screen.jpg");
        std::fs::write(&image, shot.jpeg()).map_err(|e| e.to_string())?;
        command.arg("--image").arg(&image);
    }
    command.arg("-");
    Ok(message.as_bytes().to_vec())
}

/// 写入标准输入，然后从标准输出逐行读事件，直到拿到结果、出错、进程退出或超时
fn wait_for_answer(tool: Tool, child: &mut Child, stdin: Vec<u8>) -> Result<String, String> {
    let (mut input, output, errors) = match (child.stdin.take(), child.stdout.take(), child.stderr.take()) {
        (Some(i), Some(o), Some(e)) => (i, o, e),
        _ => return Err("no pipes".into()),
    };
    // 带截图的消息比管道的缓冲区大，另起线程写，不卡住读取
    std::thread::spawn(move || {
        let _ = input.write_all(&stdin);
    });
    let (tx, rx) = mpsc::channel::<Result<String, String>>();
    std::thread::spawn(move || {
        let mut last = None;
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            let Ok(event) = serde_json::from_str::<Value>(&line) else {
                // Antigravity 没登录时会打印登录链接，然后原地等一分钟：不等，直接报错
                if tool == Tool::Antigravity && line.contains("Authentication required") {
                    let _ = tx.send(Err(crate::i18n::tr("还没有登录：请在终端里运行一次 agy 并登录", "not signed in: run agy in a terminal once and sign in", "ログインしていません。ターミナルで agy を一度実行してログインしてください").into()));
                    return;
                }
                continue;
            };
            let step = match tool {
                Tool::Claude => claude_event(&event),
                Tool::Codex => codex_event(&event, &mut last),
                Tool::Antigravity => antigravity_event(&event),
            };
            if let Some(done) = step {
                let _ = tx.send(done);
                return;
            }
        }
        // 没给结果就退出了：错误信息在标准错误里
        let mut text = String::new();
        let _ = BufReader::new(errors).read_to_string(&mut text);
        let tail: String = text.trim().chars().rev().take(300).collect::<Vec<_>>().into_iter().rev().collect();
        let _ = tx.send(Err(if tail.is_empty() { "exited without an answer".into() } else { tail }));
    });
    match rx.recv_timeout(if tool == Tool::Antigravity { ANTIGRAVITY_TIMEOUT } else { TIMEOUT }) {
        Ok(Ok(text)) if text.trim().is_empty() => Err(format!("{} returned nothing", tool.name())),
        Ok(done) => done.map(|t| t.trim().to_string()).map_err(|e| format!("{}: {e}", tool.name())),
        Err(_) => Err(format!("{} timed out", tool.name())),
    }
}

/// Claude Code 的事件：只看最后的 result（is_error 时 result 里是错误信息，比如没登录）
fn claude_event(event: &Value) -> Option<Result<String, String>> {
    if event["type"] != "result" {
        return None;
    }
    let text = event["result"].as_str().unwrap_or("").to_string();
    Some(if event["is_error"].as_bool().unwrap_or(false) || event["subtype"] != "success" {
        Err(if text.is_empty() { event["subtype"].as_str().unwrap_or("error").to_string() } else { text })
    } else {
        Ok(text)
    })
}

/// Codex 的事件：记下模型说的最后一段话，到 turn.completed 时返回
fn codex_event(event: &Value, last: &mut Option<String>) -> Option<Result<String, String>> {
    match event["type"].as_str()? {
        "item.completed" if event["item"]["type"] == "agent_message" => {
            *last = event["item"]["text"].as_str().map(str::to_string);
            None
        }
        "turn.completed" => Some(Ok(last.take().unwrap_or_default())),
        "turn.failed" => Some(Err(event["error"]["message"].as_str().unwrap_or("turn failed").to_string())),
        "error" => Some(Err(event["message"].as_str().unwrap_or("error").to_string())),
        _ => None,
    }
}

/// Antigravity 的事件：只看最后的 result（status 不是 SUCCESS 时 error 里是原因）
fn antigravity_event(event: &Value) -> Option<Result<String, String>> {
    if event["event"] != "result" {
        return None;
    }
    let result = &event["result"];
    Some(if result["status"] == "SUCCESS" {
        Ok(result["response"].as_str().unwrap_or("").to_string())
    } else {
        Err(result["error"].as_str().filter(|e| !e.is_empty()).or(result["status"].as_str()).unwrap_or("error").to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 本进程启动后环境变量过时了（多出来的、改过的），子进程用的仍是系统里现在的值
    #[cfg(windows)]
    #[test]
    fn child_environment_is_current() {
        std::env::set_var("AOIDE_TEST_STALE", "old");
        let env = environment();
        let has = |name: &str| env.iter().any(|(n, v)| n.eq_ignore_ascii_case(name) && !v.is_empty());
        assert!(!has("AOIDE_TEST_STALE"));
        // 命令行工具要靠这些找到自己的配置和 cmd
        for name in ["PATH", "SystemRoot", "ComSpec", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP"] {
            assert!(has(name), "{name}");
        }
        assert!(!search_path(&env).is_empty());
    }

    /// 手动运行：看子进程会拿到的某个环境变量
    /// VAR=名字 cargo test --lib print_child_variable -- --ignored --nocapture
    #[test]
    #[ignore]
    fn print_child_variable() {
        let name = std::env::var("VAR").unwrap();
        println!("own: {:?}", std::env::var_os(&name));
        println!("child: {:?}", environment().into_iter().find(|(n, _)| n.eq_ignore_ascii_case(&name)));
    }

    #[test]
    fn reads_claude_events() {
        assert_eq!(claude_event(&json!({ "type": "system", "subtype": "init" })), None);
        assert_eq!(claude_event(&json!({ "type": "assistant", "message": {} })), None);
        assert_eq!(claude_event(&json!({ "type": "result", "subtype": "success", "is_error": false, "result": "你好" })), Some(Ok("你好".into())));
        assert_eq!(
            claude_event(&json!({ "type": "result", "subtype": "success", "is_error": true, "result": "Invalid API key · Please run /login" })),
            Some(Err("Invalid API key · Please run /login".into()))
        );
        assert_eq!(claude_event(&json!({ "type": "result", "subtype": "error_during_execution" })), Some(Err("error_during_execution".into())));
    }

    #[test]
    fn reads_codex_events() {
        let mut last = None;
        assert_eq!(codex_event(&json!({ "type": "thread.started" }), &mut last), None);
        assert_eq!(codex_event(&json!({ "type": "item.completed", "item": { "type": "reasoning", "text": "…" } }), &mut last), None);
        assert_eq!(codex_event(&json!({ "type": "item.completed", "item": { "type": "agent_message", "text": "你好" } }), &mut last), None);
        assert_eq!(codex_event(&json!({ "type": "turn.completed" }), &mut last), Some(Ok("你好".into())));
        assert_eq!(codex_event(&json!({ "type": "turn.failed", "error": { "message": "model not supported" } }), &mut last), Some(Err("model not supported".into())));
        assert_eq!(codex_event(&json!({ "type": "error", "message": "not logged in" }), &mut last), Some(Err("not logged in".into())));
    }

    #[test]
    fn reads_antigravity_events() {
        assert_eq!(antigravity_event(&json!({ "event": "init", "init": {} })), None);
        assert_eq!(antigravity_event(&json!({ "event": "step_update", "step_update": { "text_delta": "你" } })), None);
        assert_eq!(antigravity_event(&json!({ "event": "result", "result": { "status": "SUCCESS", "response": "你好\n" } })), Some(Ok("你好\n".into())));
        assert_eq!(
            antigravity_event(&json!({ "event": "result", "result": { "status": "ERROR", "response": "", "error": "authentication failed or timed out" } })),
            Some(Err("authentication failed or timed out".into()))
        );
    }

    /// 手动运行（会真的调用 Antigravity）：对比预热和不预热的耗时
    /// cargo test --lib antigravity_warm_real -- --ignored --nocapture
    #[test]
    #[ignore]
    fn antigravity_warm_real() {
        let mut cfg = Config::load();
        cfg.llm_sources = vec!["antigravity".into()];
        let prompt = "Clean up this transcript and output only the text: 嗯那个明天下午三点开会然后记得带电脑";
        let timed = |label: &str| {
            let start = Instant::now();
            let out = ask(Tool::Antigravity, None, prompt, None, &cfg);
            println!("{label}: {:?} -> {out:?}", start.elapsed());
        };
        timed("cold");
        warm(&cfg);
        std::thread::sleep(Duration::from_secs(5));
        timed("warm 1");
        timed("warm 2");
        timed("cold again");
        cool();
    }

    #[test]
    fn locates_commands() {
        let dir = std::env::temp_dir().join(format!("aoide-cli-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let name = if cfg!(windows) { "sometool.cmd" } else { "sometool" };
        std::fs::write(dir.join(name), "").unwrap();
        assert_eq!(locate("sometool", std::slice::from_ref(&dir)), Some(dir.join(name)));
        assert_eq!(locate("othertool", std::slice::from_ref(&dir)), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
