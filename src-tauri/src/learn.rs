//! 从用户的手动修改中学习：识别结果粘贴进输入框后，观察这段文字被改成了什么，
//! 找出改正的专有名词和术语，静默存入词库（vocab.rs）
//!
//! 流程：
//! 1. 粘贴后记下输入框全文，用插入位置前后的原文作为锚点，之后每 0.5 秒、以及每次按键后，重新定位这段文字。
//!    按键后的读取让「改完马上按回车发送」也能读到清空前的最后一版
//! 2. 观察结束时比对一次：焦点离开输入框、输入框被清空（聊天发送）、开始下一次语音输入、或观察满 3 分钟。
//!    不在「停下几秒」时比对：用输入法打字时，还没选字的拼音、假名留在输入框里，停下想一想很正常，
//!    这时比对会把拼音当成改正。结束时还残留着没选字的内容（见 composing）的话，用之前最后一版没有残留的
//! 3. 改动太大（整句重写、输入框清空后的占位文字）、没有替换任何文字（纯增删）的不学
//! 4. 整段修改交给 LLM（llm::find_terms）：只有「纠正了识别错误，且改对的是专有名词或术语」的才学。
//!    改对的是常用词（「全线」改成「权限」）不学：那要靠每次结合上下文判断，记下来反而会在用户真说「全线」时改错。
//!    LLM 给的词对必须真的来自这次修改（见 grounded），只改大小写、数字写法、整句的都不算（见 acceptable）
//!
//! 用户不用确认：学到的词条只在读音对得上时才会被带进提示词，而且由 LLM 结合上下文决定用不用，学错一个代价很小；
//! 设置页可以查看和删除

use crate::config::Config;
use crate::focus::TextWatch;
use crate::phonetic::is_cjk;
use crate::{llm, vocab};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(500);
/// 检查有没有按键的间隔
const TICK: Duration = Duration::from_millis(25);
/// 按键后等多久再读，让目标程序先处理完这个键
const KEY_DELAY: Duration = Duration::from_millis(50);
/// 按键触发的读取，两次之间至少隔多久（连续打字时不至于读得太频繁）
const MIN_GAP: Duration = Duration::from_millis(100);
/// 焦点离开 / 文字找不到持续多久后结束观察
const GONE: Duration = Duration::from_millis(1200);
/// 最长观察时间
const MAX_WATCH: Duration = Duration::from_secs(180);

/// 每开始一次新的观察（或新的语音输入）加一，旧的观察据此结束
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// 开始新的语音输入时调用：结束正在进行的观察（结束前会把已有的修改比对一次）
pub fn stop_watching() {
    GENERATION.fetch_add(1, Ordering::SeqCst);
}

/// 粘贴完成后调用：在后台观察焦点输入框里这段文字的修改
pub fn watch(inserted: String, cfg: Config) {
    let inserted = inserted.trim().replace("\r\n", "\n");
    if inserted.chars().count() < 2 {
        return;
    }
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    thread::spawn(move || {
        // 等目标程序处理完粘贴
        thread::sleep(Duration::from_millis(400));
        let Some(w) = TextWatch::focused() else {
            log::info!("Learn: focused control is not readable, not watching");
            return;
        };
        let timing = Timing { poll: POLL, tick: TICK, key_delay: KEY_DELAY, min_gap: MIN_GAP, gone: GONE, max: MAX_WATCH };
        observe(&w, &inserted, &GENERATION, generation, timing, |old, new| process(old, new, &cfg));
    });
}

/// 被观察的输入框：实际是 focus::TextWatch，测试里用按时间变化的脚本模拟
trait Source {
    fn text(&self) -> Option<String>;
    fn still_focused(&self) -> bool;
    /// 用户按下的键的计数，变了就说明按过键
    fn keys(&self) -> u64;
}

impl Source for TextWatch {
    fn text(&self) -> Option<String> {
        TextWatch::text(self)
    }
    fn still_focused(&self) -> bool {
        TextWatch::still_focused(self)
    }
    fn keys(&self) -> u64 {
        crate::hotkeys::key_presses()
    }
}

#[derive(Clone, Copy)]
struct Timing {
    poll: Duration,
    tick: Duration,
    key_delay: Duration,
    min_gap: Duration,
    gone: Duration,
    max: Duration,
}

/// 观察循环：观察结束时（焦点离开、文字消失、超时、计数器 counter 变得不等于 generation 即开始了新的语音输入）
/// 有修改的话调用一次 on_edit(插入的版本, 改后的版本)
fn observe(src: &impl Source, inserted: &str, counter: &AtomicU64, generation: u64, timing: Timing, mut on_edit: impl FnMut(&str, &str)) {
    let Some(start) = src.text() else { return };
    let Some(pos) = start.rfind(inserted) else {
        log::info!("Learn: inserted text not found in the control, not watching");
        return;
    };
    let prefix = start[..pos].to_string();
    let suffix = start[pos + inserted.len()..].to_string();
    let started = Instant::now();
    let mut current = inserted.to_string(); // 最近一次定位到的版本
    let mut settled = inserted.to_string(); // 最近一版没有残留输入法未选字内容的
    let mut gone_since: Option<Instant> = None;
    let mut last_read = Instant::now();
    let mut seen_keys = src.keys();
    // 按过键、还没读的话，最后一次按键的时间
    let mut key_at: Option<Instant> = None;

    loop {
        thread::sleep(timing.tick);
        if counter.load(Ordering::SeqCst) != generation || started.elapsed() > timing.max {
            break;
        }
        let keys = src.keys();
        if keys != seen_keys {
            seen_keys = keys;
            key_at = Some(Instant::now());
        }
        // 读取只更新「最近一次看到的版本」；比对仍要等改动停下、焦点离开、文字消失等（见下面）
        let key_due = key_at.is_some_and(|t| t.elapsed() >= timing.key_delay) && last_read.elapsed() >= timing.min_gap;
        if key_due || last_read.elapsed() >= timing.poll {
            key_at = None;
            last_read = Instant::now();
            let located = src.text().and_then(|s| region(&s, &prefix, &suffix).map(str::to_string));
            match located.filter(|r| !r.trim().is_empty()) {
                // 和上一版几乎没有相同的内容：多半是消息发出去、输入框清空后显示的占位文字
                // （如「Queue another message」），不是用户改的。当作文字已消失，保留最后一次看到的版本
                Some(r) if rewritten(&current, &r) => gone_since = gone_since.or(Some(Instant::now())),
                Some(r) => {
                    if r != current {
                        if !composing(inserted, &r) {
                            settled = r.clone();
                        }
                        current = r;
                    }
                    gone_since = if src.still_focused() { None } else { gone_since.or(Some(Instant::now())) };
                }
                // 找不到这段文字（比如消息已发送、输入框被清空）：保留最后一次看到的版本
                None => gone_since = gone_since.or(Some(Instant::now())),
            }
        }
        if gone_since.is_some_and(|t| t.elapsed() >= timing.gone) {
            break;
        }
    }
    if current != settled {
        log::info!("Learn: the last version still had unconverted input method text, using the one before it");
    }
    if settled != inserted {
        on_edit(inserted, &settled);
    }
}

/// 改后的文字里有没有输入法还没选字的内容（中文拼音、日文罗马字）。只看改动的部分，原文本来就有的不算：
/// - 拼音带分隔符：小写字母和 ' 组成、至少一个 '（如 ce'shi），紧挨着非 ASCII 字符（中文、全角标点）。
///   英文的 don't 前后是空格和字母，不会算进来
/// - 假名后面紧跟小写字母：日文输入时还没凑成假名的罗马字（如 しおr）
fn composing(old: &str, new: &str) -> bool {
    let a: Vec<char> = old.chars().collect();
    let b: Vec<char> = new.chars().collect();
    let pre = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suf = a[pre..].iter().rev().zip(b[pre..].iter().rev()).take_while(|(x, y)| x == y).count();
    // 改动的部分前后各带一个字，用来看它紧挨着什么
    let lo = pre.saturating_sub(1);
    let hi = (b.len() - suf + 1).min(b.len());
    let part = &b[lo..hi];
    let kana = |c: char| ('\u{3041}'..='\u{30FF}').contains(&c);
    if part.windows(2).any(|w| kana(w[0]) && w[1].is_ascii_lowercase()) {
        return true;
    }
    // 找由小写字母和 ' 组成、含 ' 的一段，看它两端
    let mut i = 0;
    while i < part.len() {
        if !part[i].is_ascii_lowercase() {
            i += 1;
            continue;
        }
        let start = i;
        while i < part.len() && (part[i].is_ascii_lowercase() || part[i] == '\'') {
            i += 1;
        }
        let run = &part[start..i];
        let separated = run.windows(3).any(|w| w[0].is_ascii_lowercase() && w[1] == '\'' && w[2].is_ascii_lowercase());
        let beside_wide = (start > 0 && !part[start - 1].is_ascii()) || (i < part.len() && !part[i].is_ascii());
        if separated && beside_wide {
            return true;
        }
    }
    false
}

/// 在全文里定位插入的那段文字：优先用完整的前后文，前后文被改动过时退而用紧挨着的 20 个字符
fn region<'a>(s: &'a str, prefix: &str, suffix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() + suffix.len() && s.starts_with(prefix) && s.ends_with(suffix) {
        return Some(&s[prefix.len()..s.len() - suffix.len()]);
    }
    let tail: String = {
        let chars: Vec<char> = prefix.chars().collect();
        chars[chars.len().saturating_sub(20)..].iter().collect()
    };
    let head: String = suffix.chars().take(20).collect();
    let a = if tail.is_empty() { 0 } else { s.find(&tail)? + tail.len() };
    let b = if head.is_empty() { s.len() } else { a + s[a..].find(&head)? };
    Some(&s[a..b])
}

/// 比对一次修改，把改正的专有名词静默存入词库（见 vocab.rs）；词条被改回误识别写法的记下来。没配置 LLM 时不学：
/// 只靠本地比对分不出改对的是专有名词还是常用词
fn process(old: &str, new: &str, cfg: &Config) {
    // 用户把 Aoide 改成的词条又改回去了：记下来，那种误识别写法以后少用（见 vocab::reverted）
    if cfg.vocab_enabled {
        vocab::reverted(old, new);
    }
    if !cfg.llm_ready() {
        return;
    }
    for (wrong, right) in decide(old, new, |old, new| llm::find_terms(old, new, cfg)) {
        log::info!("Learn: term {right:?} (recognized as {wrong:?})");
        vocab::learn(&wrong, &right);
    }
}

/// 决定从一次修改里学哪些词条，返回「识别结果里的写法 → 词条」。find 是 LLM 审查：
/// 找出修改里改对的专有名词、术语，返回的词对由这里核对确实来自这次修改；调用失败时什么都不学
pub(crate) fn decide(old: &str, new: &str, find: impl FnOnce(&str, &str) -> Result<Vec<(String, String)>, String>) -> Vec<(String, String)> {
    if rewritten(old, new) {
        log::info!("Learn: the text was mostly rewritten or replaced, nothing to learn");
        return Vec::new();
    }
    if !changes(old, new).2 {
        return Vec::new(); // 没有替换任何文字（纯增删），不可能是纠正
    }
    let pairs = match find(old, new) {
        Ok(pairs) => pairs,
        Err(e) => {
            log::warn!("Learn: LLM review failed, nothing learned: {e}");
            return Vec::new();
        }
    };
    let mut out: Vec<(String, String)> = Vec::new();
    for (wrong, right) in pairs {
        let (wrong, right) = tidy(&wrong, &right);
        if !acceptable(&wrong, &right) || !grounded(old, new, &wrong, &right) {
            log::info!("Learn: LLM entry {wrong:?} -> {right:?} dropped (not from this edit)");
            continue;
        }
        if !out.iter().any(|(w, r)| *w == wrong && *r == right) {
            out.push((wrong, right));
        }
    }
    out
}

/// 按字比对：返回原文、改后文字里各个字是否被改动过，以及有没有「替换」（同一处既删又加）
fn changes(old: &str, new: &str) -> (Vec<bool>, Vec<bool>, bool) {
    let (oc, nc): (Vec<char>, Vec<char>) = (old.chars().collect(), new.chars().collect());
    let (mut co, mut cn) = (vec![false; oc.len()], vec![false; nc.len()]);
    let mut replaced = false;
    let (mut hunk_old, mut hunk_new) = (false, false);
    for op in similar::capture_diff_slices(similar::Algorithm::Myers, &oc, &nc) {
        let (tag, o, n) = op.as_tag_tuple();
        if tag == similar::DiffTag::Equal {
            (hunk_old, hunk_new) = (false, false);
            continue;
        }
        hunk_old |= !o.is_empty();
        hunk_new |= !n.is_empty();
        replaced |= hunk_old && hunk_new;
        o.for_each(|i| co[i] = true);
        n.for_each(|i| cn[i] = true);
    }
    (co, cn, replaced)
}

/// LLM 给的词对确实来自这次修改：误识别的写法出现在原文里、正确写法出现在改后的文字里，且各自盖住了改动过的字
fn grounded(old: &str, new: &str, wrong: &str, right: &str) -> bool {
    let covers = |text: &str, changed: &[bool], word: &str| {
        let (t, w): (Vec<char>, Vec<char>) = (text.chars().collect(), word.chars().collect());
        !w.is_empty() && w.len() <= t.len() && (0..=t.len() - w.len()).any(|i| t[i..i + w.len()] == w[..] && changed[i..i + w.len()].contains(&true))
    };
    let (co, cn, _) = changes(old, new);
    covers(old, &co, wrong) && covers(new, &cn, right)
}

/// 词对本身能不能当词条：不是只改大小写、数字写法；两边都不超过 12 个汉字、4 个单词，不含标点（不是整句），
/// 正确写法至少 2 个汉字或 2 个字母
fn acceptable(wrong: &str, right: &str) -> bool {
    if wrong.is_empty() || right.is_empty() || wrong == right {
        return false;
    }
    if wrong.to_lowercase() == right.to_lowercase() || wrong.chars().chain(right.chars()).any(|c| c.is_ascii_digit()) {
        return false;
    }
    let cjk = |s: &str| s.chars().filter(|&c| is_cjk(c)).count();
    let words = |s: &str| s.split_whitespace().count();
    // 词条里可以有连字符、撇号、点（LS-DYNA、Chancellor's、Node.js），其他标点说明是一句话
    let sentence = |s: &str| s.chars().any(|c| !(c.is_alphanumeric() || is_cjk(c) || c.is_whitespace() || "-'’.".contains(c)));
    let letters = right.chars().filter(|c| c.is_ascii_alphabetic()).count();
    [wrong, right].iter().all(|s| cjk(s) <= 12 && words(s) <= 4 && !sentence(s)) && (cjk(right) >= 2 || letters >= 2)
}

/// 分词单位：一个汉字、一个西文单词（字母数字连写）、一段空白，或一个其他字符；返回字符下标范围
fn tokens(chars: &[char]) -> Vec<(usize, usize)> {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '\'' || c == '-';
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let mut j = i + 1;
        if word(c) {
            while j < chars.len() && word(chars[j]) {
                j += 1;
            }
        } else if c.is_whitespace() {
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
        }
        out.push((i, j));
        i = j;
    }
    out
}

pub(crate) fn jieba() -> &'static jieba_rs::Jieba {
    static J: OnceLock<jieba_rs::Jieba> = OnceLock::new();
    J.get_or_init(jieba_rs::Jieba::new)
}

/// 去掉两端的空白和标点
fn trim_marks(s: &str) -> String {
    s.trim_matches(|c: char| !(c.is_alphanumeric() || is_cjk(c))).to_string()
}

/// 整理词对：去掉两端的标点；正确写法带着原文没有的所有格 's（Transancellous → Chancellor's）时去掉，词条只记词本身
fn tidy(wrong: &str, right: &str) -> (String, String) {
    let (wrong, mut right) = (trim_marks(wrong), trim_marks(right));
    for ending in ["'s", "’s"] {
        if right.ends_with(ending) && !wrong.ends_with(ending) && right.len() > ending.len() + 1 {
            right.truncate(right.len() - ending.len());
        }
    }
    (wrong, right)
}

/// 改动是不是大到不像在纠正识别错误：按字（中文）/ 按词（西文）比对，超过一半变了。
/// 整句重写、输入框清空后显示的占位文字都属于这种
fn rewritten(old: &str, new: &str) -> bool {
    let split = |s: &str| {
        let chars: Vec<char> = s.chars().collect();
        tokens(&chars).into_iter().map(|(a, b)| chars[a..b].iter().collect::<String>()).collect::<Vec<_>>()
    };
    let (os, ns) = (split(old), split(new));
    let (mut changed_old, mut changed_new) = (0, 0);
    for op in similar::capture_diff_slices(similar::Algorithm::Myers, &os, &ns) {
        let (tag, o, n) = op.as_tag_tuple();
        if tag != similar::DiffTag::Equal {
            changed_old += o.len();
            changed_new += n.len();
        }
    }
    changed_old.max(changed_new) * 2 > os.len().max(ns.len()).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decided(old: &str, new: &str, answer: Result<Vec<(&str, &str)>, &str>) -> (Vec<(String, String)>, bool) {
        let mut asked = false;
        let got = decide(old, new, |_, _| {
            asked = true;
            answer.map(|v| v.into_iter().map(|(w, r)| (w.into(), r.into())).collect()).map_err(String::from)
        });
        (got, asked)
    }

    #[test]
    fn learns_what_the_llm_finds() {
        let (old, new) = ("我们来看一下在静止曲线上的表现", "我们来看一下在净值曲线上的表现");
        let (got, asked) = decided(old, new, Ok(vec![("静止曲线", "净值曲线")]));
        assert!(asked);
        assert_eq!(got, [("静止曲线".into(), "净值曲线".into())]);
        // LLM 判断不是专有名词（没给）、调用出错：什么都不学
        assert!(decided(old, new, Ok(vec![])).0.is_empty());
        assert!(decided(old, new, Err("timeout")).0.is_empty());
        // 所有格不进词条
        let got = decided("the Transancellous office said no", "the Chancellor's office said no", Ok(vec![("Transancellous", "Chancellor's")])).0;
        assert_eq!(got, [("Transancellous".into(), "Chancellor".into())]);
    }

    #[test]
    fn drops_llm_entries_not_from_the_edit() {
        let (old, new) = ("我们来看一下在静止曲线上的表现", "我们来看一下在净值曲线上的表现");
        // 编出来的、没改动过的部分
        let answer = vec![("静止", "禁止"), ("表现", "表演"), ("曲线", "曲线图"), ("看一下", "看一看")];
        assert!(decided(old, new, Ok(answer)).0.is_empty());
        // 整段被换掉（输入框清空后的占位文字）：不问
        let (got, asked) = decided("既然你都发现有错了，那你就把它修了吧", "Queue another message", Ok(vec![("你", "message")]));
        assert!(got.is_empty() && !asked);
        // 整句当词条
        assert!(decided("帮我提交并且推送到远程", "帮我提交并且推到远程，谢谢", Ok(vec![("推送到远程", "推到远程，谢谢")])).0.is_empty());
        // 纯增删：不问
        let (got, asked) = decided("明天开会", "明天下午开会", Ok(vec![("开会", "下午开会")]));
        assert!(got.is_empty() && !asked);
        // 只改大小写、数字写法
        assert!(decided("hello world", "Hello world", Ok(vec![("hello", "Hello")])).0.is_empty());
        assert!(decided("下午三点开会", "下午3点开会", Ok(vec![("三", "3")])).0.is_empty());
    }

    /// 按时间变化的输入框：script 为 (从开始算起的毫秒数, 文字, 焦点是否还在)，取最近一个已到时间的状态；
    /// keys 为各次按键的毫秒数
    struct Scripted {
        start: Instant,
        script: Vec<(u64, Option<&'static str>, bool)>,
        keys: Vec<u64>,
    }

    impl Scripted {
        fn now(&self) -> (Option<&'static str>, bool) {
            let t = self.start.elapsed().as_millis() as u64;
            let (_, text, focused) = self.script.iter().rev().find(|(at, ..)| *at <= t).unwrap();
            (*text, *focused)
        }
    }

    impl Source for Scripted {
        fn text(&self) -> Option<String> {
            self.now().0.map(str::to_string)
        }
        fn still_focused(&self) -> bool {
            self.now().1
        }
        fn keys(&self) -> u64 {
            let t = self.start.elapsed().as_millis() as u64;
            self.keys.iter().filter(|&&at| at <= t).count() as u64
        }
    }

    const FAST: Timing = Timing {
        poll: Duration::from_millis(10),
        tick: Duration::from_millis(5),
        key_delay: Duration::from_millis(10),
        min_gap: Duration::from_millis(10),
        gone: Duration::from_millis(60),
        max: Duration::from_secs(3),
    };

    fn run(script: Vec<(u64, Option<&'static str>, bool)>, inserted: &str, counter: &AtomicU64) -> Vec<(String, String)> {
        run_with(script, vec![], inserted, counter, FAST)
    }

    fn run_with(
        script: Vec<(u64, Option<&'static str>, bool)>,
        keys: Vec<u64>,
        inserted: &str,
        counter: &AtomicU64,
        timing: Timing,
    ) -> Vec<(String, String)> {
        let src = Scripted { start: Instant::now(), script, keys };
        let mut edits = Vec::new();
        observe(&src, inserted, counter, 0, timing, |a, b| edits.push((a.to_string(), b.to_string())));
        edits
    }

    #[test]
    fn ignores_placeholder_after_sending() {
        // 改完按回车发送：输入框清空，读到的是占位文字。要比对的是发送前的最后一版
        let edits = run(
            vec![
                (0, Some("我用思维到图整理需求"), true),
                (30, Some("我用思维导图整理需求"), true),
                (60, Some("Queue another message"), true),
            ],
            "我用思维到图整理需求",
            &AtomicU64::new(0),
        );
        assert_eq!(edits, [("我用思维到图整理需求".into(), "我用思维导图整理需求".into())]);
    }

    #[test]
    fn observes_edit_then_focus_leaves() {
        let edits = run(
            vec![
                (0, Some("前文。我用思维到图整理需求"), true),
                (40, Some("前文。我用思维导图整理需求"), true),
                (400, Some("前文。我用思维导图整理需求"), false),
            ],
            "我用思维到图整理需求",
            &AtomicU64::new(0),
        );
        assert_eq!(edits, [("我用思维到图整理需求".into(), "我用思维导图整理需求".into())]);
    }

    #[test]
    fn keeps_last_edit_when_message_is_sent() {
        // 改完马上发送（输入框清空），还没等到「停下 2.5 秒」：用清空前最后看到的版本
        let edits = run(
            vec![(0, Some("思维到图很好用"), true), (30, Some("思维导图很好用"), true), (60, Some(""), true)],
            "思维到图很好用",
            &AtomicU64::new(0),
        );
        assert_eq!(edits, [("思维到图很好用".into(), "思维导图很好用".into())]);
    }

    #[test]
    fn reads_right_after_keys_between_polls() {
        // 改完不到一个定时读取的间隔就按回车发送：靠按键后的那次读取拿到清空前的版本
        let slow = Timing { poll: Duration::from_secs(10), ..FAST };
        let script = || vec![(0, Some("思维到图很好用"), true), (30, Some("思维导图很好用"), true), (80, Some(""), true)];
        let edits = run_with(script(), vec![30, 80], "思维到图很好用", &AtomicU64::new(0), slow);
        assert_eq!(edits, [("思维到图很好用".into(), "思维导图很好用".into())]);
        // 没有按键时，只靠定时读取就看不到这次修改（说明上面确实是按键触发的读取）
        let counter = AtomicU64::new(0);
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(200));
                counter.fetch_add(1, Ordering::SeqCst);
            });
            assert!(run_with(script(), vec![], "思维到图很好用", &counter, slow).is_empty());
        });
    }

    #[test]
    fn compares_once_when_watching_ends() {
        // 中间停了很久的两次修改：观察结束时一起比对一次
        let edits = run(
            vec![
                (0, Some("用奥伊德和tori写的"), true),
                (30, Some("用Aoide和tori写的"), true),
                (300, Some("用Aoide和Tauri写的"), true),
                (600, Some("用Aoide和Tauri写的"), false),
            ],
            "用奥伊德和tori写的",
            &AtomicU64::new(0),
        );
        assert_eq!(edits, [("用奥伊德和tori写的".into(), "用Aoide和Tauri写的".into())]);
    }

    #[test]
    fn ignores_unconverted_input_method_text() {
        // 打拼音时停下来想（拼音留在输入框里很久），选好字后发送：只比对选好字的版本
        let edits = run(
            vec![
                (0, Some("我用思维到图整理需求"), true),
                (30, Some("我用思维dao'tu整理需求"), true),
                (300, Some("我用思维导图整理需求"), true),
                (330, Some(""), true),
            ],
            "我用思维到图整理需求",
            &AtomicU64::new(0),
        );
        assert_eq!(edits, [("我用思维到图整理需求".into(), "我用思维导图整理需求".into())]);
        // 拼音还没选字焦点就离开了：用残留之前的版本（这里没改过，就不比对）
        let edits = run(
            vec![(0, Some("我用思维到图整理需求"), true), (30, Some("我用思维dao'tu整理需求"), true), (300, Some("我用思维dao'tu整理需求"), false)],
            "我用思维到图整理需求",
            &AtomicU64::new(0),
        );
        assert!(edits.is_empty());
    }

    #[test]
    fn detects_composing_text() {
        let base = "如果是你改的词。后面";
        assert!(composing(base, "如果是你改的词。ce'shi'ce'shi后面"));
        assert!(composing("我用思维到图整理", "我用思维dao'tu整理"));
        assert!(composing("詩織さんにお願い", "しおrさんにお願い"));
        // 改完的正常文字
        assert!(!composing(base, "如果是你改的词。测试测试后面"));
        assert!(!composing("瑞克特很好用", "react很好用"));
        assert!(!composing("I dont know", "I don't know"));
        assert!(!composing("我说 dont 吧", "我说 don't 吧"));
        // 原文里本来就有的不算
        assert!(!composing("他说ni'hao。", "她说ni'hao。"));
    }

    #[test]
    fn stops_when_next_dictation_starts() {
        let counter = AtomicU64::new(0);
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(80));
                counter.fetch_add(1, Ordering::SeqCst); // 开始了新的语音输入
            });
            let edits = run(vec![(0, Some("思维到图"), true), (30, Some("思维导图"), true)], "思维到图", &counter);
            assert_eq!(edits, [("思维到图".into(), "思维导图".into())]);
        });
    }

    #[test]
    fn locates_inserted_text() {
        assert_eq!(region("前文。思维导图很好用。后文", "前文。", "。后文"), Some("思维导图很好用"));
        // 前文被改动过：用紧挨着的 20 个字符定位
        assert_eq!(region("改过的前文。思维导图很好用。后文", "前文。", "。后文"), Some("思维导图很好用"));
        // 插入在末尾，后面又接着打了字
        assert_eq!(region("你好思维导图，再见", "你好", ""), Some("思维导图，再见"));
    }
}
