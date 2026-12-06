//! 用户词库：专有名词等的正确写法，以及见过的误识别写法
//!
//! 存在 %APPDATA%\Aoide\vocabulary.json。来源有两种：设置页手动添加；用户手动修改识别结果时自动学习（learn.rs）。
//! 使用方式（controller.rs）：
//! - 找出识别结果里可疑的地方（出现了记过的误识别写法，或有读音相近的片段），交给 LLM 逐处结合上下文判断，
//!   只把它判定为识别错误的那几处改成正确写法（llm::check_spots）。没配置 LLM 时不纠正。
//!   不按词库直接替换，也不把词库附在润色的提示词里：误识别写法往往本身也是用户会说的词
//!   （「AI」之于「agent」、「Next」之于「Nuxt」），前者见到就换，后者模型看到词条也会照着全换，把说对的改错
//! - whisper 模型额外把词条放进初始提示，让识别本身更偏向这些词（优先最近用到的）
//!
//! 大小有上限（设置页的「词库大小上限」）：平时不删，保存时超出上限才按「最久没用到、用得最少」
//! 删掉自动学到的词条，手动添加的不删。学到、用来改正了一处识别错误，都算用到一次

use crate::phonetic::{self, is_cjk};
use serde::{Deserialize, Serialize};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Variant {
    /// 误识别成的写法
    pub text: String,
    /// 自动学到的次数
    #[serde(default)]
    pub count: u32,
    /// 用户手动添加
    #[serde(default)]
    pub manual: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    pub id: u64,
    /// 正确写法
    pub term: String,
    #[serde(default)]
    pub variants: Vec<Variant>,
    /// 手动添加（false 为自动学到）
    #[serde(default)]
    pub manual: bool,
    #[serde(default = "enabled_default")]
    pub enabled: bool,
    /// 最后一次用到的时间（Unix 秒）；旧版本存的词条没有，按创建时间算（见 last_used）
    #[serde(default)]
    pub last_used: u64,
    /// 用到的次数
    #[serde(default)]
    pub uses: u32,
}

fn enabled_default() -> bool {
    true
}

impl Entry {
    /// 最后一次用到的时间；没记录过就用创建时间（id 是创建时的毫秒时间戳）
    fn last_used(&self) -> u64 {
        self.last_used.max(self.id / 1000)
    }

    fn touch(&mut self) {
        self.last_used = now_secs();
        self.uses = self.uses.saturating_add(1);
    }
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// 词库文件的大小上限（字节）
static LIMIT: AtomicU64 = AtomicU64::new(10 * 1024 * 1024);

/// 设置大小上限；当前已经超出时立即按新上限整理
pub fn set_size_limit(bytes: u64) {
    LIMIT.store(bytes.max(16 * 1024), Ordering::SeqCst);
    with(|entries| {
        if serialize(entries).len() as u64 > LIMIT.load(Ordering::SeqCst) {
            save(entries);
        }
    });
}

/// 词库文件当前的大小（字节）
pub fn size() -> u64 {
    with(|entries| serialize(entries).len() as u64)
}

fn serialize(entries: &[Entry]) -> String {
    serde_json::to_string_pretty(entries).expect("vocabulary is serializable")
}

/// 超出大小上限时，按「最久没用到、用得最少」删掉自动学到的词条，直到回到上限以内；返回删了几条
fn prune(entries: &mut Vec<Entry>) -> usize {
    let limit = LIMIT.load(Ordering::SeqCst) as usize;
    let mut total = serialize(entries).len();
    if total <= limit {
        return 0;
    }
    let mut candidates: Vec<(u64, u32, u64)> =
        entries.iter().filter(|e| !e.manual).map(|e| (e.last_used(), e.uses, e.id)).collect();
    candidates.sort();
    let mut removed = Vec::new();
    for (_, _, id) in candidates {
        if total <= limit {
            break;
        }
        if let Some(e) = entries.iter().find(|e| e.id == id) {
            // 这一条在文件里大约占的字节（缩进后的 JSON 再加分隔符）
            total = total.saturating_sub(serialize(std::slice::from_ref(e)).len());
            removed.push(id);
        }
    }
    entries.retain(|e| !removed.contains(&e.id));
    removed.len()
}

/// 一次学习对词库的改动，用于撤销
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    NewEntry { id: u64 },
    NewVariant { id: u64, text: String },
    MoreCount { id: u64, text: String },
}

static STORE: Mutex<Option<Vec<Entry>>> = Mutex::new(None);

fn file() -> PathBuf {
    crate::config::data_dir().join("vocabulary.json")
}

fn with<R>(f: impl FnOnce(&mut Vec<Entry>) -> R) -> R {
    let mut guard = STORE.lock().unwrap();
    let entries = guard.get_or_insert_with(|| {
        std::fs::read_to_string(file()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    });
    f(entries)
}

/// 保存；超出大小上限时先整理（见 prune）
fn save(entries: &mut Vec<Entry>) {
    let removed = prune(entries);
    if removed > 0 {
        log::info!("Vocabulary over its size limit: removed {removed} least recently used learned entries");
    }
    let _ = std::fs::create_dir_all(crate::config::data_dir());
    if let Err(e) = std::fs::write(file(), serialize(entries)) {
        log::error!("Save vocabulary failed: {e}");
    }
}

fn new_id(entries: &[Entry]) -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    now.max(entries.iter().map(|e| e.id + 1).max().unwrap_or(0))
}

pub fn all() -> Vec<Entry> {
    with(|e| e.clone())
}

/// 手动添加：正确写法 + 可选的误识别写法；正确写法已存在时合并
pub fn add_manual(term: &str, variants: &[String]) -> Result<(), String> {
    let term = term.trim();
    if term.is_empty() {
        return Err(crate::i18n::tr("请填写正确写法", "Enter the correct spelling", "正しい表記を入力してください").into());
    }
    with(|entries| {
        let idx = match entries.iter().position(|e| e.term == term) {
            Some(i) => i,
            None => {
                let id = new_id(entries);
                entries.push(Entry { id, term: term.into(), variants: vec![], manual: true, enabled: true, last_used: now_secs(), uses: 0 });
                entries.len() - 1
            }
        };
        let entry = &mut entries[idx];
        entry.manual = true;
        for v in variants.iter().map(|v| v.trim()).filter(|v| !v.is_empty() && *v != term) {
            match entry.variants.iter_mut().find(|x| x.text == v) {
                Some(x) => x.manual = true,
                None => entry.variants.push(Variant { text: v.into(), count: 0, manual: true }),
            }
        }
        save(entries);
        Ok(())
    })
}

pub fn remove(id: u64) {
    with(|entries| {
        entries.retain(|e| e.id != id);
        save(entries);
    })
}

pub fn remove_variant(id: u64, text: &str) {
    with(|entries| {
        if let Some(e) = entries.iter_mut().find(|e| e.id == id) {
            e.variants.retain(|v| v.text != text);
        }
        save(entries);
    })
}

pub fn set_enabled(id: u64, enabled: bool) {
    with(|entries| {
        if let Some(e) = entries.iter_mut().find(|e| e.id == id) {
            e.enabled = enabled;
        }
        save(entries);
    })
}

/// 学到一次纠正「wrong → right」；返回对词库的改动（用于撤销）
pub fn learn(wrong: &str, right: &str) -> Option<Change> {
    let (wrong, right) = (wrong.trim(), right.trim());
    if wrong.is_empty() || right.is_empty() || wrong == right {
        return None;
    }
    with(|entries| {
        let change = match entries.iter_mut().find(|e| e.term == right) {
            Some(e) => {
                e.enabled = true;
                e.touch();
                match e.variants.iter_mut().find(|v| v.text == wrong) {
                    Some(v) => {
                        v.count += 1;
                        Change::MoreCount { id: e.id, text: wrong.into() }
                    }
                    None => {
                        e.variants.push(Variant { text: wrong.into(), count: 1, manual: false });
                        Change::NewVariant { id: e.id, text: wrong.into() }
                    }
                }
            }
            None => {
                let id = new_id(entries);
                entries.push(Entry {
                    id,
                    term: right.into(),
                    variants: vec![Variant { text: wrong.into(), count: 1, manual: false }],
                    manual: false,
                    enabled: true,
                    last_used: now_secs(),
                    uses: 1,
                });
                Change::NewEntry { id }
            }
        };
        save(entries);
        Some(change)
    })
}

/// 撤销学习
pub fn undo(changes: &[Change]) {
    with(|entries| {
        for c in changes.iter().rev() {
            match c {
                Change::NewEntry { id } => entries.retain(|e| e.id != *id),
                Change::NewVariant { id, text } => {
                    if let Some(e) = entries.iter_mut().find(|e| e.id == *id) {
                        e.variants.retain(|v| &v.text != text);
                    }
                }
                Change::MoreCount { id, text } => {
                    if let Some(v) = entries.iter_mut().find(|e| e.id == *id).and_then(|e| e.variants.iter_mut().find(|v| &v.text == text)) {
                        v.count = v.count.saturating_sub(1);
                    }
                }
            }
        }
        save(entries);
    })
}

/// 识别结果里一处可疑的地方：这段文字可能是某个词条的误识别，要不要改由 LLM 结合上下文判断
#[derive(Clone, Debug, PartialEq)]
pub struct Suspect {
    /// 在识别结果里的字节范围
    pub range: Range<usize>,
    /// 识别结果里的写法
    pub found: String,
    /// 用户可能想说的词（词条的正确写法）；同一种误识别写法记在几个词条下时有多个
    pub options: Vec<String>,
}

/// 一次最多交给 LLM 判断多少处
const MAX_SUSPECTS: usize = 30;
/// 没记过误识别写法时，读音相似度达到这个值的片段也算可疑
const SOUNDS_ALIKE: f32 = 0.75;

/// 识别结果里可疑的地方（见 find_suspects）
pub fn suspects(text: &str) -> Vec<Suspect> {
    find_suspects(&all(), text)
}

/// word 在 text 里出现的位置（西文不分大小写、按整词匹配：前后不能紧挨字母数字）
fn occurrences(text: &str, word: &str) -> Vec<Range<usize>> {
    let word = word.trim();
    if word.is_empty() {
        return Vec::new();
    }
    // 只把 ASCII 字母转小写，字节位置不变
    let (hay, needle) = (text.to_ascii_lowercase(), word.to_ascii_lowercase());
    let latin = !word.chars().any(is_cjk);
    let boundary = |c: Option<char>| c.is_none_or(|c| !c.is_ascii_alphanumeric());
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(pos) = hay[from..].find(&needle) {
        let (a, b) = (from + pos, from + pos + needle.len());
        if !latin || (boundary(text[..a].chars().last()) && boundary(text[b..].chars().next())) {
            out.push(a..b);
        }
        from = b;
    }
    out
}

/// 找出 text 里可疑的地方，按出现的先后排列：
/// - 出现了某个词条记过的误识别写法（落在正确写法里面的不算，如「思维导图」里的「导图」）
/// - 词条没有误识别写法出现、正确写法也不在时，和它读音相近的片段（两个字的中文词条除外）
///
/// 中文里只是某个更长的常用词的一部分的不算（「前段时间」里的「前段」、「修饰语」里的「修饰」），
/// 读音相近的片段全都落在常用词里的也不算（「这个面试」里的「个面试」之于「Gemini」）：识别出来的是正常的词。
/// 这里只是找出来，一处也不改：误识别写法往往本身也是用户会说的词，改不改要看上下文
pub(crate) fn find_suspects(entries: &[Entry], text: &str) -> Vec<Suspect> {
    // 词典里两个字以上的中文词（不用新词发现，认不出的字各自成词）
    let words: Vec<Range<usize>> = if text.chars().any(is_cjk) {
        let tokens = crate::learn::jieba().cut(text, false);
        tokens.iter().filter(|t| t.end - t.start >= 2 && t.word.chars().all(is_cjk)).map(|t| t.byte_start..t.byte_end).collect()
    } else {
        Vec::new()
    };
    let inside_longer_word = |r: &Range<usize>| words.iter().any(|w| w.start <= r.start && r.end <= w.end && w.len() > r.len());
    let all_real_words = |r: &Range<usize>| {
        text[r.clone()].chars().all(is_cjk) && text[r.clone()].char_indices().all(|(i, _)| words.iter().any(|w| w.contains(&(r.start + i))))
    };
    // （0 记过的误识别写法 / 1 读音相近，范围，词条）
    let mut found: Vec<(u8, Range<usize>, &str)> = Vec::new();
    for e in entries.iter().filter(|e| e.enabled) {
        let own = occurrences(text, &e.term);
        let mut seen = false;
        for v in &e.variants {
            for r in occurrences(text, &v.text) {
                if !own.iter().any(|o| o.start < r.end && r.start < o.end) && !inside_longer_word(&r) {
                    found.push((0, r, &e.term));
                    seen = true;
                }
            }
        }
        // 两个字的中文词条不按读音找：同音、近音的两个字到处都是（「音识」之于「净值」），只认记过的误识别写法
        let sound = e.term.chars().filter(|c| !c.is_whitespace()).count() >= 3 || !e.term.chars().all(is_cjk);
        if sound && !seen && own.is_empty() {
            if let Some((_, r)) = phonetic::best_span(text, &e.term).filter(|(score, r)| *score >= SOUNDS_ALIKE && !all_real_words(r)) {
                found.push((1, r, &e.term));
            }
        }
    }
    // 互相重叠的只留一处：记过的优先于读音相近的，长的优先于短的
    found.sort_by_key(|(kind, r, _)| (*kind, std::cmp::Reverse(r.len()), r.start));
    let mut out: Vec<Suspect> = Vec::new();
    for (_, r, term) in found {
        if let Some(s) = out.iter_mut().find(|s| s.range == r) {
            if s.options.len() < 3 && !s.options.iter().any(|o| o == term) {
                s.options.push(term.to_string());
            }
        } else if out.len() < MAX_SUSPECTS && out.iter().all(|s| s.range.end <= r.start || r.end <= s.range.start) {
            out.push(Suspect { found: text[r.clone()].to_string(), range: r, options: vec![term.to_string()] });
        }
    }
    out.sort_by_key(|s| s.range.start);
    out
}

/// 把 LLM 判定为识别错误的地方改成正确写法。choices 和 suspects 一一对应，None 为保留原样
pub fn apply(text: &str, suspects: &[Suspect], choices: &[Option<String>]) -> String {
    let mut out = text.to_string();
    let mut used = Vec::new();
    // 从后往前改，前面的位置不受影响
    for (s, choice) in suspects.iter().zip(choices).rev() {
        if let Some(term) = choice {
            out.replace_range(s.range.clone(), term);
            used.push(term.clone());
        }
    }
    if !used.is_empty() {
        with(|entries| {
            for e in entries.iter_mut().filter(|e| used.contains(&e.term)) {
                e.touch();
            }
            save(entries);
        });
    }
    out
}

/// whisper 初始提示：启用的词条，最近用到的优先，最多约 200 字符
pub fn prompt_terms() -> String {
    let mut entries: Vec<Entry> = all().into_iter().filter(|e| e.enabled).collect();
    entries.sort_by_key(|e| std::cmp::Reverse(e.last_used()));
    let mut out = String::new();
    for e in &entries {
        if out.chars().count() + e.term.chars().count() > 200 {
            break;
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(&e.term.replace('\0', ""));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u64, term: &str, variants: &[&str]) -> Entry {
        Entry {
            id,
            term: term.into(),
            variants: variants.iter().map(|v| Variant { text: v.to_string(), count: 1, manual: false }).collect(),
            manual: false,
            enabled: true,
            last_used: 0,
            uses: 0,
        }
    }

    #[test]
    fn finds_suspect_spots() {
        let entries = [entry(1, "agent", &["AI"]), entry(2, "Tauri", &["tori"]), entry(3, "思维导图", &["导图", "思维到图"]), entry(4, "Aoide", &[])];
        let spots = |text: &str| find_suspects(&entries, text).into_iter().map(|s| (s.found, s.options.join("/"))).collect::<Vec<_>>();
        // 每次出现各算一处；西文按整词、不分大小写
        assert_eq!(spots("用AI写，再让 ai 检查，不要 AIGC"), [("AI".into(), "agent".into()), ("ai".into(), "agent".into())]);
        assert_eq!(spots("用 tori 写的 history"), [("tori".into(), "Tauri".into())]);
        // 落在正确写法里面的不算
        assert_eq!(spots("画一张思维导图"), []);
        assert_eq!(spots("画一张导图，再画一张思维到图"), [("导图".into(), "思维导图".into()), ("思维到图".into(), "思维导图".into())]);
        // 没记过误识别写法：读音相近的片段
        assert_eq!(spots("今天试了一下奥伊德的语音输入"), [("奥伊德".into(), "Aoide".into())]);
        assert_eq!(spots("今天天气不错"), []);
        // 只是更长的常用词的一部分：不算
        let entries = [entry(1, "前端", &["前段"]), entry(2, "休市", &["修饰"]), entry(3, "Gemini", &[])];
        let spots = |text: &str| find_suspects(&entries, text).into_iter().map(|s| s.found).collect::<Vec<_>>();
        assert_eq!(spots("前段时间我们讨论了前段的页面怎么改"), ["前段"]);
        assert_eq!(spots("这句话的修饰语太多了，港股修饰"), ["修饰"]);
        assert_eq!(spots("公开他们的这个面试的具体步骤"), Vec::<String>::new());
        // 两个字的中文词条不按读音找
        assert_eq!(find_suspects(&[entry(1, "净值", &["静止"])], "语音识别的精致程度"), []);
        // 同一种误识别写法记在两个词条下：一处，两个候选
        let both = [entry(1, "Claude", &["Cloud"]), entry(2, "Kloud", &["Cloud"])];
        assert_eq!(find_suspects(&both, "用 Cloud 写")[0].options, ["Claude", "Kloud"]);
    }

    #[test]
    fn applies_only_chosen_fixes() {
        let entries = [entry(1, "agent", &["AI"]), entry(2, "Tauri", &["tori"])];
        let text = "用AI写，再让AI调 tori 的接口";
        let suspects = find_suspects(&entries, text);
        assert_eq!(suspects.len(), 3);
        // 全部保留时不动词库文件，原样返回
        assert_eq!(apply(text, &suspects, &[None, None, None]), text);
    }

    /// 超出大小上限：删最久没用到的自动学习词条，手动添加的再久没用也留着
    #[test]
    fn prunes_least_recently_used_learned_entries() {
        let entry = |id: u64, manual: bool, last_used: u64| Entry {
            id,
            term: format!("词条{id}"),
            variants: vec![Variant { text: format!("误识别{id}"), count: 1, manual: false }],
            manual,
            enabled: true,
            last_used,
            uses: 1,
        };
        let mut entries = vec![entry(1, false, 300), entry(2, true, 100), entry(3, false, 200), entry(4, false, 400)];
        let total = serialize(&entries).len();
        let one = serialize(&entries[..1]).len();
        // 上限只够少一条
        LIMIT.store((total - one) as u64, Ordering::SeqCst);
        let removed = prune(&mut entries);
        LIMIT.store(1024 * 1024, Ordering::SeqCst);
        assert_eq!(removed, 1);
        let ids: Vec<u64> = entries.iter().map(|e| e.id).collect();
        assert_eq!(ids, [1, 2, 4]);
        // 没超出上限时一条不删
        assert_eq!(prune(&mut entries), 0);
    }
}
