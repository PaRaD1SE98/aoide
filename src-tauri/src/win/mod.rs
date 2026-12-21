//! Windows 平台实现。与 macos/mod.rs 提供相同的接口，其他模块统一通过 crate::platform 调用

mod com;
pub mod focus;
pub mod hook;
pub mod input;
pub mod mute;
pub mod overlay;
pub mod popup;
pub mod screen;
pub mod sound;

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use tauri::{App, AppHandle, Manager};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::Security::{TOKEN_DUPLICATE, TOKEN_QUERY};
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardType;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{SC_KEYMENU, WM_SYSCOMMAND};

/// 不加载这些 Vulkan 隐式层：它们会注入所有使用 Vulkan 的程序。Aoide 只用 Vulkan 做计算（whisper.cpp），
/// 游戏叠加层对它毫无用处，而腾讯 WeGame 的叠加层每次加载都会在当前目录写一个加密的 .log 文件。
/// 不整体禁用隐式层：双显卡笔记本上用于选择显卡的驱动层也是隐式层
const DISABLED_VULKAN_LAYERS: &str = "VK_LAYER_TENCENT_wegame_cross_overlay";

/// 进程启动时最先调用：必须在创建任何线程、初始化 Vulkan 之前（Vulkan 加载器在创建实例时读取这个环境变量）
pub fn prepare() {
    let value = match std::env::var("VK_LOADER_LAYERS_DISABLE") {
        Ok(v) if !v.trim().is_empty() => format!("{v},{DISABLED_VULKAN_LAYERS}"),
        _ => DISABLED_VULKAN_LAYERS.to_string(),
    };
    std::env::set_var("VK_LOADER_LAYERS_DISABLE", value);
}

/// 录音时代替默认麦克风的设备（macOS 上用于避开蓝牙耳机的麦克风）；Windows 上总是用默认麦克风
pub fn input_instead_of_default() -> Option<(String, String)> {
    None
}

/// Tauri 应用创建后、创建任何窗口前调用
pub fn setup(_app: &mut App) {
    // 禁止窗口幽灵化：界面线程短暂卡顿时，系统不会用带标题栏的默认外壳替换窗口
    unsafe { windows::Win32::UI::WindowsAndMessaging::DisableProcessWindowsGhosting() };
}

/// 系统权限：Windows 上录音和键盘钩子都不需要用户授权
pub mod permissions {
    use crate::Permissions;

    pub fn status() -> Permissions {
        Permissions { microphone: "granted", accessibility: true, screen_recording: true }
    }

    pub fn request(_kind: &str) {}
}

/// 主窗口（设置）打开时调用：不让键盘打开窗口菜单（见 no_key_menu）
pub fn main_window_shown(app: &AppHandle) {
    let Some(hwnd) = app.get_webview_window("settings").and_then(|w| w.hwnd().ok()) else { return };
    let hwnd = hwnd.0 as isize;
    // 子类化必须在窗口所属的线程（主线程）上进行
    let _ = app.run_on_main_thread(move || unsafe {
        let _ = SetWindowSubclass(HWND(hwnd as _), Some(no_key_menu), 1, 0);
    });
}

/// 主窗口关闭时调用；Windows 上没有要做的
pub fn main_window_closed(_app: &AppHandle) {}

/// 有的电脑上设置窗口在前台时，键盘钩子收不到按键（见 hook.rs），Alt 照常交给了 Windows：
/// 单按 Alt 会让窗口进入菜单模式、吞掉下一个按键；Alt+空格（语音修订的默认快捷键）会弹出窗口菜单。
/// 这两种都是 Windows 发给外层窗口的 SC_KEYMENU 命令，这里直接丢掉（鼠标打开窗口菜单、Alt+F4 不受影响）
unsafe extern "system" fn no_key_menu(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
    if msg == WM_SYSCOMMAND && (wparam.0 as u32 & 0xFFF0) == SC_KEYMENU {
        return LRESULT(0);
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

/// Windows 显示语言：中文 zh、日语 ja，其他 en
pub fn system_language() -> &'static str {
    const LANG_CHINESE: u16 = 0x04;
    const LANG_JAPANESE: u16 = 0x11;
    match unsafe { GetUserDefaultUILanguage() } & 0x3ff {
        LANG_CHINESE => "zh",
        LANG_JAPANESE => "ja",
        _ => "en",
    }
}

/// 是否日文键盘（JIS 布局，空格右侧是「変換」「カタカナ ひらがな」，不一定有右 Alt）
pub fn jis_keyboard() -> bool {
    const JAPANESE_KEYBOARD: i32 = 7;
    unsafe { GetKeyboardType(0) == JAPANESE_KEYBOARD }
}

/// 剪贴板内容每次改变都会变化的序号
pub fn clipboard_sequence() -> u64 {
    unsafe { GetClipboardSequenceNumber() }.into()
}

/// 现在的系统和用户环境变量，和从开始菜单新打开的程序拿到的一样；取不到时返回 None。
/// 本进程自己的环境变量停在启动那一刻，更新后自动重启还会沿用旧进程的，用户后来改的都看不到
pub fn current_environment() -> Option<Vec<(OsString, OsString)>> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE, &mut token).ok()?;
        let mut block = std::ptr::null_mut();
        let created = CreateEnvironmentBlock(&mut block, Some(token), false);
        let _ = CloseHandle(token);
        created.ok()?;

        // 一串以 0 结尾的「名字=值」，最后再多一个 0
        let mut vars = Vec::new();
        let mut entry = block as *const u16;
        while *entry != 0 {
            let len = (0..).take_while(|&i| *entry.add(i) != 0).count();
            let text = std::slice::from_raw_parts(entry, len);
            // 从第二个字符找等号：「=C:=C:\」这种以等号开头的是系统内部用的，不要
            if let Some(eq) = text.iter().skip(1).position(|&c| c == b'=' as u16).map(|i| i + 1) {
                if text[0] != b'=' as u16 {
                    vars.push((OsString::from_wide(&text[..eq]), OsString::from_wide(&text[eq + 1..])));
                }
            }
            entry = entry.add(len + 1);
        }
        let _ = DestroyEnvironmentBlock(block);
        Some(vars)
    }
}

/// 用默认程序打开文件、文件夹或网址
pub fn open(target: impl AsRef<std::ffi::OsStr>) -> std::io::Result<()> {
    std::process::Command::new("explorer").arg(target).spawn().map(|_| ())
}
