//! 用户词库（术语表）：专有名词和领域术语的正确写法
//!
//! 存在 %APPDATA%\Aoide\terms.json。来源有两种：设置页手动添加；用户手动改正识别结果时，
//! LLM 判断改对的是专有名词或术语才自动学（learn.rs），静默入库。
//!
//! 只存「正确写法」，不存「误识别 → 正确写法」的纠错规则：听错的写法下次不一定还会听错，
//! 听错也可能是用户自己说错、发音不准，而且误识别写法往往本身就是用户会说的词（「最后」之于「税后」、「Next」之于「Nuxt」）。
//! 见过的误识别写法（heard）只用来检索：找出识别结果里可能说到某个词条的地方，从不直接替换。
//!
//! 使用方式（controller.rs）：
//! - 识别后按读音和见过的误识别写法，找出这次可能说到的词条（find），最多 MAX_PROMPT_TERMS 个，
//!   附进润色、插入、翻译、修订的提示词（llm::GLOSSARY_PROMPT）：只给一串正确写法，由 LLM 结合上下文判断。
//!   每次只带相关的几个，提示词的长度和词库的大小无关
//! - 短语音不走 LLM 时，只有读音高度吻合的地方（Suspect::strong）才单独交给 LLM 逐处判断（llm::check_spots）
//! - whisper 模型和语音识别 API 把分数最高的一些词条放进初始提示（prompt_terms），让识别本身更偏向这些词
//!
//! 增长控制：
//! - 每个词条有一个随时间衰减的分数（半衰期 HALF_LIFE）：学到、出现在最终输出里都加分
//! - 自动学到的词条超过上限（设置页的「词条数上限」）时，删掉分数最低的；手动添加的不删
//! - 误识别写法逐个记账：之后在识别结果里出现时，最终输出改成了词条记一次 fix，原样保留记一次 keep；
//!   keep 比 fix 多出 DROP_HEARD 次的删掉（那是用户平时就会说的词）。用户把输出里的词条又改回这种写法时（Aoide 改错了），
//!   一次记 REVERT_KEEPS 次 keep，改回两次就删掉
//! - 自动学到的词条和已有词条只差大小写时合并；改正的原文正好是一个自动学到的词条时（maridian → meridian），
//!   说明那个词条本身就拼错了，并进新词条

use crate::phonetic::{self, is_cjk};
use serde::{Deserialize, Serialize};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// 见过的一种误识别写法
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Heard {
    pub text: String,
    /// 在识别结果里出现、最终输出改成了词条的次数（学到的那一次也算）
    #[serde(default)]
    pub fixes: u32,
    /// 在识别结果里出现、最终输出原样保留的次数
    #[serde(default)]
    pub keeps: u32,
    /// 用户手动添加
    #[serde(default)]
    pub manual: bool,
}

impl Heard {
    /// 改对过的次数多于保留的次数：可以据此在短语音里单独检查
    fn trusted(&self) -> bool {
        self.fixes + u32::from(self.manual) > self.keeps
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Term {
    /// 创建时的毫秒时间戳
    pub id: u64,
    /// 正确写法
    pub text: String,
    #[serde(default)]
    pub heard: Vec<Heard>,
    /// 手动添加（false 为自动学到）：不参与淘汰
    #[serde(default)]
    pub manual: bool,
    /// 衰减后的分数，对应 scored_at 那一刻（见 score_at）
    #[serde(default)]
    pub score: f32,
    #[serde(default)]
    pub scored_at: u64,
    /// 最后一次学到或出现在输出里的时间（Unix 秒）
    #[serde(default)]
    pub last_seen: u64,
    /// 学到、出现在输出里的总次数
    #[serde(default)]
    pub hits: u32,
}

/// 分数的半衰期：30 天
const HALF_LIFE: f32 = 30.0 * 24.0 * 3600.0;
/// 学到一次（用户亲手改正）加的分
const LEARN_POINTS: f32 = 2.0;
/// 出现在最终输出里一次加的分
const HIT_POINTS: f32 = 1.0;
/// 每个词条最多记几种误识别写法
const MAX_HEARD: usize = 6;
/// 误识别写法保留的次数比改对的次数多出这么多时删掉
const DROP_HEARD: u32 = 3;
/// 用户把词条改回误识别写法一次，记几次 keep
const REVERT_KEEPS: u32 = 2;

impl Term {
    /// now 时刻的分数
    fn score_at(&self, now: u64) -> f32 {
        self.score * 0.5f32.powf(now.saturating_sub(self.scored_at) as f32 / HALF_LIFE)
    }

    fn bump(&mut self, points: f32, now: u64) {
        self.score = self.score_at(now) + points;
        self.scored_at = now;
        self.last_seen = now;
        self.hits = self.hits.saturating_add(1);
    }
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// 自动学到的词条数上限
static LIMIT: AtomicUsize = AtomicUsize::new(300);

/// 设置词条数上限；当前已经超出时立即按新上限整理
pub fn set_limit(n: u32) {
    LIMIT.store((n as usize).max(MIN_LIMIT), Ordering::SeqCst);
    with(|terms| {
        if terms.iter().filter(|t| !t.manual).count() > LIMIT.load(Ordering::SeqCst) {
            save(terms);
        }
    });
}

/// 设置页允许的最小上限
pub const MIN_LIMIT: usize = 20;

/// 自动学到的词条超出上限时，删掉现在分数最低的（同分先删旧的）；返回删了几条
fn prune(terms: &mut Vec<Term>, limit: usize, now: u64) -> usize {
    let learned = terms.iter().filter(|t| !t.manual).count();
    if learned <= limit {
        return 0;
    }
    let mut candidates: Vec<(f32, u64)> = terms.iter().filter(|t| !t.manual).map(|t| (t.score_at(now), t.id)).collect();
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let removed: Vec<u64> = candidates.iter().take(learned - limit).map(|&(_, id)| id).collect();
    terms.retain(|t| !removed.contains(&t.id));
    removed.len()
}

static STORE: Mutex<Option<Vec<Term>>> = Mutex::new(None);

fn file() -> PathBuf {
    crate::config::data_dir().join("terms.json")
}

/// 0.6 及以前的词库（「误识别 → 正确写法」的对照表）
fn old_file() -> PathBuf {
    crate::config::data_dir().join("vocabulary.json")
}

fn with<R>(f: impl FnOnce(&mut Vec<Term>) -> R) -> R {
    let mut guard = STORE.lock().unwrap();
    let terms = guard.get_or_insert_with(load);
    f(terms)
}

fn load() -> Vec<Term> {
    if let Ok(s) = std::fs::read_to_string(file()) {
        return serde_json::from_str(&s).unwrap_or_default();
    }
    migrate().unwrap_or_default()
}

/// 从 0.6 及以前的词库迁移：那里自动学到的大多是一次性的纠错规则（常用词、带上下文的短语），不再沿用，
/// 只保留手动添加的词条（手动添加的误识别写法留作检索用）。旧文件改名为 vocabulary.v1.json 留作备份
fn migrate() -> Option<Vec<Term>> {
    #[derive(Deserialize)]
    struct OldVariant {
        text: String,
        #[serde(default)]
        manual: bool,
    }
    #[derive(Deserialize)]
    struct OldEntry {
        id: u64,
        term: String,
        #[serde(default)]
        variants: Vec<OldVariant>,
        #[serde(default)]
        manual: bool,
    }
    let old = std::fs::read_to_string(old_file()).ok()?;
    let entries: Vec<OldEntry> = serde_json::from_str(&old).ok()?;
    let now = now_secs();
    let mut terms: Vec<Term> = entries
        .into_iter()
        .filter(|e| e.manual && !e.term.trim().is_empty())
        .map(|e| Term {
            id: e.id,
            text: e.term,
            heard: e.variants.into_iter().filter(|v| v.manual).map(|v| Heard { text: v.text, fixes: 0, keeps: 0, manual: true }).collect(),
            manual: true,
            score: 0.0,
            scored_at: now,
            last_seen: 0,
            hits: 0,
        })
        .collect();
    let backup = crate::config::data_dir().join("vocabulary.v1.json");
    match std::fs::rename(old_file(), &backup) {
        Ok(()) => log::info!("Vocabulary: moved the old vocabulary to {}, kept {} manually added term(s)", backup.display(), terms.len()),
        Err(e) => log::warn!("Vocabulary: could not move the old vocabulary aside: {e}"),
    }
    save(&mut terms);
    Some(terms)
}

/// 保存；自动学到的词条超出上限时先整理（见 prune）
fn save(terms: &mut Vec<Term>) {
    let removed = prune(terms, LIMIT.load(Ordering::SeqCst), now_secs());
    if removed > 0 {
        log::info!("Vocabulary over its limit: removed {removed} learned term(s) with the lowest scores");
    }
    let _ = std::fs::create_dir_all(crate::config::data_dir());
    let json = serde_json::to_string_pretty(terms).expect("vocabulary is serializable");
    if let Err(e) = std::fs::write(file(), json) {
        log::error!("Save vocabulary failed: {e}");
    }
}

fn new_id(terms: &[Term]) -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    now.max(terms.iter().map(|t| t.id + 1).max().unwrap_or(0))
}

pub fn all() -> Vec<Term> {
    with(|t| t.clone())
}

/// 手动添加：正确写法 + 可选的误识别写法（只用来检索）；写法已存在时合并
pub fn add_manual(text: &str, heard: &[String]) -> Result<(), String> {
    let text = text.trim();
    if text.is_empty() {
        return Err(crate::i18n::tr("请填写正确写法", "Enter the correct spelling", "正しい表記を入力してください").into());
    }
    with(|terms| {
        let now = now_secs();
        let idx = match terms.iter().position(|t| t.text == text) {
            Some(i) => i,
            None => {
                let id = new_id(terms);
                terms.push(Term { id, text: text.into(), heard: vec![], manual: true, score: 0.0, scored_at: now, last_seen: 0, hits: 0 });
                terms.len() - 1
            }
        };
        let term = &mut terms[idx];
        term.manual = true;
        for h in heard.iter().map(|h| h.trim()).filter(|h| !h.is_empty() && *h != text) {
            match term.heard.iter_mut().find(|x| x.text == h) {
                Some(x) => x.manual = true,
                None => term.heard.push(Heard { text: h.into(), fixes: 0, keeps: 0, manual: true }),
            }
        }
        save(terms);
        Ok(())
    })
}

pub fn remove(id: u64) {
    with(|terms| {
        terms.retain(|t| t.id != id);
        save(terms);
    })
}

pub fn remove_heard(id: u64, text: &str) {
    with(|terms| {
        if let Some(t) = terms.iter_mut().find(|t| t.id == id) {
            t.heard.retain(|h| h.text != text);
        }
        save(terms);
    })
}

/// 学到一个词条：用户把识别结果里的 wrong 改成了专有名词 right（由 learn.rs 判断过）
pub fn learn(wrong: &str, right: &str) {
    with(|terms| {
        if learn_into(terms, wrong, right, now_secs()) {
            save(terms);
        }
    })
}

/// 见 learn；返回词库有没有变
fn learn_into(terms: &mut Vec<Term>, wrong: &str, right: &str, now: u64) -> bool {
    let (wrong, right) = (wrong.trim(), right.trim());
    if wrong.is_empty() || right.is_empty() || wrong.eq_ignore_ascii_case(right) {
        return false;
    }
    // 改正的原文正好是一个自动学到的词条：那个词条本身拼错了（maridian → meridian），并进来
    let mut merged: Vec<Heard> = Vec::new();
    let mut misspelt_score = 0.0;
    terms.retain(|t| {
        if !t.manual && t.text.eq_ignore_ascii_case(wrong) {
            merged.extend(t.heard.iter().cloned());
            misspelt_score = t.score_at(now);
            false
        } else {
            true
        }
    });
    let idx = match terms.iter().position(|t| t.text == right).or_else(|| terms.iter().position(|t| t.text.eq_ignore_ascii_case(right))) {
        Some(i) => {
            // 只差大小写：用最近一次改成的写法（手动添加的保持原样）
            if !terms[i].manual {
                terms[i].text = right.into();
            }
            i
        }
        None => {
            let id = new_id(terms);
            terms.push(Term { id, text: right.into(), heard: vec![], manual: false, score: misspelt_score, scored_at: now, last_seen: now, hits: 0 });
            terms.len() - 1
        }
    };
    let term = &mut terms[idx];
    term.bump(LEARN_POINTS, now);
    merged.push(Heard { text: wrong.into(), fixes: 1, keeps: 0, manual: false });
    for h in merged {
        if h.text.eq_ignore_ascii_case(&term.text) {
            continue;
        }
        match term.heard.iter_mut().find(|x| x.text.eq_ignore_ascii_case(&h.text)) {
            Some(x) => x.fixes += h.fixes,
            None => term.heard.push(h),
        }
    }
    trim_heard(term);
    true
}

/// 删掉总是被原样保留的误识别写法；超过 MAX_HEARD 种时删掉最不可靠的
fn trim_heard(term: &mut Term) {
    term.heard.retain(|h| h.manual || h.keeps < h.fixes + DROP_HEARD);
    if term.heard.len() > MAX_HEARD {
        term.heard.sort_by_key(|h| std::cmp::Reverse((h.manual, i64::from(h.fixes) - i64::from(h.keeps))));
        term.heard.truncate(MAX_HEARD);
    }
}

/// 识别结果里一处可疑的地方：这段文字可能是某个词条的误识别，要不要改由 LLM 结合上下文判断
#[derive(Clone, Debug, PartialEq)]
pub struct Suspect {
    /// 在识别结果里的字节范围
    pub range: Range<usize>,
    /// 识别结果里的写法
    pub found: String,
    /// 用户可能想说的词条；同一种误识别写法记在几个词条下时有多个
    pub options: Vec<String>,
    /// 是记过的误识别写法（否则是读音相近）
    pub heard: bool,
    /// 读音高度吻合，或是改对过多次的误识别写法：短语音不走 LLM 时也值得单独检查
    pub strong: bool,
}

/// 在一段识别结果里找到的词条
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    /// 可疑的地方，按出现的先后排列
    pub suspects: Vec<Suspect>,
    /// 这次可能说到的词条，最相关的在前，附进 LLM 的提示词；包括识别结果里已经写对的
    pub terms: Vec<String>,
}

impl Found {
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// 只留下值得在短语音里单独检查的地方
    pub fn strong(&self) -> Vec<Suspect> {
        self.suspects.iter().filter(|s| s.strong).cloned().collect()
    }
}

/// 一次最多标出多少处可疑的地方
const MAX_SUSPECTS: usize = 30;
/// 一次最多往提示词里放多少个词条
pub const MAX_PROMPT_TERMS: usize = 12;
/// 读音相似度达到这个值的片段算可疑（词条没有误识别写法出现、正确写法也不在时）
const SOUNDS_ALIKE: f32 = 0.75;
/// 读音相似度达到这个值算高度吻合
const STRONG: f32 = 0.85;

/// 识别结果里可能说到的词条（见 find_in）
pub fn find(text: &str) -> Found {
    find_in(&all(), text)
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

fn contains(text: &str, word: &str) -> bool {
    !occurrences(text, word).is_empty()
}

/// 找出 text 里可能说到的词条：
/// - 词条的正确写法已经出现（识别对了）：只放进 terms
/// - 出现了某个词条记过的误识别写法（落在正确写法里面的不算，如「思维导图」里的「导图」）
/// - 词条没有误识别写法出现、正确写法也不在时，和它读音相近的片段（两个字的中文词条除外）
///
/// 中文里只是某个更长的常用词的一部分的不算（「前段时间」里的「前段」、「修饰语」里的「修饰」），
/// 读音相近的片段全都落在常用词里的也不算（「这个面试」里的「个面试」之于「Gemini」）：识别出来的是正常的词。
/// 这里只是找出来，一处也不改
pub(crate) fn find_in(terms: &[Term], text: &str) -> Found {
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
    // （0 记过的误识别写法 / 1 读音相近，范围，词条，是否高度吻合）
    let mut found: Vec<(u8, Range<usize>, &str, bool)> = Vec::new();
    let mut present: Vec<&str> = Vec::new();
    for t in terms {
        let own = occurrences(text, &t.text);
        if !own.is_empty() {
            present.push(&t.text);
        }
        let mut seen = false;
        for h in &t.heard {
            for r in occurrences(text, &h.text) {
                if !own.iter().any(|o| o.start < r.end && r.start < o.end) && !inside_longer_word(&r) {
                    let strong = h.trusted() || phonetic::similarity(&text[r.clone()], &t.text) >= STRONG;
                    found.push((0, r, &t.text, strong));
                    seen = true;
                }
            }
        }
        // 两个字的中文词条不按读音找：同音、近音的两个字到处都是（「音识」之于「净值」），只认记过的误识别写法
        let sound = t.text.chars().filter(|c| !c.is_whitespace()).count() >= 3 || !t.text.chars().all(is_cjk);
        if sound && !seen && own.is_empty() {
            if let Some((score, r)) = phonetic::best_span(text, &t.text).filter(|(score, r)| *score >= SOUNDS_ALIKE && !all_real_words(r)) {
                found.push((1, r, &t.text, score >= STRONG));
            }
        }
    }
    // 互相重叠的只留一处：记过的优先于读音相近的，高度吻合的优先，长的优先于短的
    found.sort_by_key(|(kind, r, _, strong)| (*kind, !*strong, std::cmp::Reverse(r.len()), r.start));
    let mut suspects: Vec<Suspect> = Vec::new();
    let mut ranked: Vec<&str> = Vec::new();
    for (kind, r, term, strong) in found {
        if let Some(s) = suspects.iter_mut().find(|s| s.range == r) {
            if s.options.len() < 3 && !s.options.iter().any(|o| o == term) {
                s.options.push(term.to_string());
                s.strong |= strong;
                ranked.push(term);
            }
        } else if suspects.len() < MAX_SUSPECTS && suspects.iter().all(|s| s.range.end <= r.start || r.end <= s.range.start) {
            suspects.push(Suspect { found: text[r.clone()].to_string(), range: r, options: vec![term.to_string()], heard: kind == 0, strong });
            ranked.push(term);
        }
    }
    suspects.sort_by_key(|s| s.range.start);
    let mut out: Vec<String> = Vec::new();
    for term in ranked.into_iter().chain(present) {
        if out.len() < MAX_PROMPT_TERMS && !out.iter().any(|o| o == term) {
            out.push(term.to_string());
        }
    }
    Found { suspects, terms: out }
}

/// 把 LLM 判定为识别错误的地方改成词条。choices 和 suspects 一一对应，None 为保留原样
pub fn apply(text: &str, suspects: &[Suspect], choices: &[Option<String>]) -> String {
    let mut out = text.to_string();
    // 从后往前改，前面的位置不受影响
    for (s, choice) in suspects.iter().zip(choices).rev() {
        if let Some(term) = choice {
            out.replace_range(s.range.clone(), term);
        }
    }
    out
}

/// 一段识别结果（found 是在里面找到的词条）得到最终输出后记账：出现在输出里的词条加分；
/// judged 是 LLM 判断过的可疑地方，其中记过的误识别写法按输出里有没有改成词条，记一次 fix 或 keep
pub fn record(found: &Found, output: &str, judged: &[Suspect]) {
    if found.is_empty() {
        return;
    }
    with(|terms| {
        if record_into(terms, found, output, judged, now_secs()) {
            save(terms);
        }
    })
}

/// 见 record；返回词库有没有变
fn record_into(terms: &mut [Term], found: &Found, output: &str, judged: &[Suspect], now: u64) -> bool {
    let mut changed = false;
    for t in terms.iter_mut() {
        if !found.terms.contains(&t.text) {
            continue;
        }
        let used = contains(output, &t.text);
        if used {
            t.bump(HIT_POINTS, now);
            changed = true;
        }
        for s in judged.iter().filter(|s| s.heard && s.options.contains(&t.text)) {
            if let Some(h) = t.heard.iter_mut().find(|h| h.text.eq_ignore_ascii_case(&s.found)) {
                if used {
                    h.fixes += 1;
                } else {
                    h.keeps += 1;
                }
                changed = true;
            }
        }
        trim_heard(t);
    }
    changed
}

/// 用户手动修改了 Aoide 输入的文字（old → new，见 learn.rs）：把输出里的词条又改回了某种误识别写法的，
/// 说明这次是 Aoide 改错了（用户说的就是那个词），这种写法记 REVERT_KEEPS 次 keep
pub fn reverted(old: &str, new: &str) {
    with(|terms| {
        if reverted_into(terms, old, new) {
            save(terms);
        }
    })
}

/// 见 reverted；返回词库有没有变
fn reverted_into(terms: &mut [Term], old: &str, new: &str) -> bool {
    let count = |text: &str, word: &str| occurrences(text, word).len();
    let mut changed = false;
    for t in terms.iter_mut() {
        if count(new, &t.text) >= count(old, &t.text) {
            continue;
        }
        for h in t.heard.iter_mut().filter(|h| count(new, &h.text) > count(old, &h.text)) {
            log::info!("Vocabulary: {:?} changed back to {:?} by the user", t.text, h.text);
            h.keeps += REVERT_KEEPS;
            changed = true;
        }
        trim_heard(t);
    }
    changed
}

/// whisper / 语音识别 API 的初始提示：手动添加的在前，其余按现在的分数，最多约 200 字符
pub fn prompt_terms() -> String {
    let now = now_secs();
    let mut terms = all();
    terms.sort_by(|a, b| b.manual.cmp(&a.manual).then(b.score_at(now).total_cmp(&a.score_at(now))));
    let mut out = String::new();
    for t in &terms {
        if out.chars().count() + t.text.chars().count() > 200 {
            break;
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(&t.text.replace('\0', ""));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(text: &str, fixes: u32, keeps: u32) -> Heard {
        Heard { text: text.into(), fixes, keeps, manual: false }
    }

    pub(crate) fn term(id: u64, text: &str, heard_as: &[&str]) -> Term {
        Term {
            id,
            text: text.into(),
            heard: heard_as.iter().map(|h| heard(h, 1, 0)).collect(),
            manual: false,
            score: 0.0,
            scored_at: 0,
            last_seen: 0,
            hits: 0,
        }
    }

    fn spots(terms: &[Term], text: &str) -> Vec<(String, String)> {
        find_in(terms, text).suspects.into_iter().map(|s| (s.found, s.options.join("/"))).collect()
    }

    #[test]
    fn finds_suspect_spots() {
        let terms = [term(1, "agent", &["AI"]), term(2, "Tauri", &["tori"]), term(3, "思维导图", &["导图", "思维到图"]), term(4, "Aoide", &[])];
        // 每次出现各算一处；西文按整词、不分大小写
        assert_eq!(spots(&terms, "用AI写，再让 ai 检查，不要 AIGC"), [("AI".into(), "agent".into()), ("ai".into(), "agent".into())]);
        assert_eq!(spots(&terms, "用 tori 写的 history"), [("tori".into(), "Tauri".into())]);
        // 落在正确写法里面的不算
        assert_eq!(spots(&terms, "画一张思维导图"), []);
        assert_eq!(spots(&terms, "画一张导图，再画一张思维到图"), [("导图".into(), "思维导图".into()), ("思维到图".into(), "思维导图".into())]);
        // 没记过误识别写法：读音相近的片段
        assert_eq!(spots(&terms, "今天试了一下奥伊德的语音输入"), [("奥伊德".into(), "Aoide".into())]);
        assert_eq!(spots(&terms, "今天天气不错"), []);
        // 只是更长的常用词的一部分：不算
        let terms = [term(1, "前端", &["前段"]), term(2, "休市", &["修饰"]), term(3, "Gemini", &[])];
        let found = |text: &str| find_in(&terms, text).suspects.into_iter().map(|s| s.found).collect::<Vec<_>>();
        assert_eq!(found("前段时间我们讨论了前段的页面怎么改"), ["前段"]);
        assert_eq!(found("这句话的修饰语太多了，港股修饰"), ["修饰"]);
        assert_eq!(found("公开他们的这个面试的具体步骤"), Vec::<String>::new());
        // 两个字的中文词条不按读音找
        assert_eq!(spots(&[term(1, "净值", &["静止"])], "语音识别的精致程度"), []);
        // 同一种误识别写法记在两个词条下：一处，两个候选
        let both = [term(1, "Claude", &["Cloud"]), term(2, "Kloud", &["Cloud"])];
        assert_eq!(find_in(&both, "用 Cloud 写").suspects[0].options, ["Claude", "Kloud"]);
    }

    #[test]
    fn lists_relevant_terms_only() {
        let terms = [term(1, "Tauri", &["tori"]), term(2, "Gemini", &[]), term(3, "思维导图", &[]), term(4, "Nuxt", &[])];
        // 可疑的在前，已经写对的在后；没说到的不放
        assert_eq!(find_in(&terms, "用 tori 和 Gemini 写").terms, ["Tauri", "Gemini"]);
        assert!(find_in(&terms, "今天天气不错").is_empty());
        // 不管词库多大，一次最多放 MAX_PROMPT_TERMS 个
        let many: Vec<Term> = (0..50).map(|i| term(i, &format!("Term{i}"), &[])).collect();
        let text: String = (0..50).map(|i| format!("Term{i} ")).collect();
        assert_eq!(find_in(&many, &text).terms.len(), MAX_PROMPT_TERMS);
    }

    #[test]
    fn strong_spots() {
        // 读音完全一样：高度吻合
        let found = find_in(&[term(1, "思维导图", &[])], "我用思维到图整理了一下");
        assert!(found.suspects[0].strong);
        // 改对过的误识别写法：可靠；保留的次数不比改对的少：不可靠
        let mut t = term(1, "Nuxt", &[]);
        t.heard = vec![heard("Next", 1, 0)];
        assert!(find_in(&[t.clone()], "用 Next 写的").suspects[0].strong);
        t.heard = vec![heard("Next", 1, 1)];
        let found = find_in(&[t], "用 Next 写的");
        assert!(!found.suspects[0].strong);
        assert!(found.strong().is_empty());
        // 但仍然放进提示词
        assert_eq!(found.terms, ["Nuxt"]);
    }

    #[test]
    fn applies_only_chosen_fixes() {
        let terms = [term(1, "agent", &["AI"]), term(2, "Tauri", &["tori"])];
        let text = "用AI写，再让AI调 tori 的接口";
        let found = find_in(&terms, text);
        assert_eq!(found.suspects.len(), 3);
        assert_eq!(apply(text, &found.suspects, &[None, None, None]), text);
        assert_eq!(apply(text, &found.suspects, &[None, None, Some("Tauri".into())]), "用AI写，再让AI调 Tauri 的接口");
    }

    #[test]
    fn learns_terms() {
        let mut terms = vec![];
        assert!(learn_into(&mut terms, "tori", "Tauri", 100));
        assert_eq!(terms.len(), 1);
        assert_eq!((terms[0].text.as_str(), terms[0].heard[0].text.as_str(), terms[0].heard[0].fixes), ("Tauri", "tori", 1));
        // 再学一次：同一个词条，误识别写法记一次
        learn_into(&mut terms, "tori", "Tauri", 200);
        learn_into(&mut terms, "托瑞", "Tauri", 300);
        assert_eq!(terms.len(), 1);
        assert_eq!(terms[0].heard.iter().map(|h| (h.text.as_str(), h.fixes)).collect::<Vec<_>>(), [("tori", 2), ("托瑞", 1)]);
        // 只差大小写：合并，用最近一次的写法
        learn_into(&mut terms, "tari", "tauri", 400);
        assert_eq!(terms.len(), 1);
        assert_eq!(terms[0].text, "tauri");
        // 改正的原文正好是自动学到的词条：那个词条拼错了，并进来
        let mut terms = vec![];
        learn_into(&mut terms, "瑞典", "maridian", 100);
        learn_into(&mut terms, "maridian", "meridian", 200);
        assert_eq!(terms.len(), 1);
        assert_eq!(terms[0].text, "meridian");
        assert_eq!(terms[0].heard.iter().map(|h| h.text.as_str()).collect::<Vec<_>>(), ["瑞典", "maridian"]);
        // 只改大小写不算
        assert!(!learn_into(&mut terms, "Meridian", "meridian", 300));
    }

    #[test]
    fn records_outcomes() {
        let mut terms = vec![term(1, "Nuxt", &["Next"]), term(2, "Tauri", &[])];
        // 说的就是 Next：保留，记一次 keep；Tauri 出现在输出里：加分
        let found = find_in(&terms, "用 Next 写的，打包用 Tauri");
        assert_eq!(found.terms, ["Nuxt", "Tauri"]);
        assert!(record_into(&mut terms, &found, "用 Next 写的，打包用 Tauri。", &found.suspects, 1000));
        assert_eq!((terms[0].heard[0].fixes, terms[0].heard[0].keeps, terms[0].hits), (1, 1, 0));
        assert_eq!(terms[1].hits, 1);
        // 一直保留：多出 DROP_HEARD 次后删掉这种误识别写法
        for _ in 0..DROP_HEARD {
            let found = find_in(&terms, "用 Next 写的");
            if found.is_empty() {
                break;
            }
            record_into(&mut terms, &found, "用 Next 写的。", &found.suspects, 2000);
        }
        assert!(terms[0].heard.is_empty());
        // 改成了词条：记一次 fix
        let mut terms = vec![term(1, "Nuxt", &["Next"])];
        let found = find_in(&terms, "框架用的 Next");
        record_into(&mut terms, &found, "框架用的 Nuxt。", &found.suspects, 1000);
        assert_eq!((terms[0].heard[0].fixes, terms[0].heard[0].keeps, terms[0].hits), (2, 0, 1));
        // LLM 没判断过（短语音里读音不够吻合、没单独检查）：只给出现的词条加分，不记 keep
        let mut terms = vec![term(1, "Nuxt", &["Next"]), term(2, "Tauri", &[])];
        let found = find_in(&terms, "用 Next 写的，打包用 Tauri");
        record_into(&mut terms, &found, "用 Next 写的，打包用 Tauri", &[], 1000);
        assert_eq!((terms[0].heard[0].keeps, terms[1].hits), (0, 1));
    }

    #[test]
    fn learns_from_reverts() {
        let mut terms = vec![term(1, "Claude", &["Cloud"])];
        // 用户把 Aoide 改成的 Claude 又改回 Cloud：不可靠了
        assert!(reverted_into(&mut terms, "我们的Claude服务器又涨价了", "我们的Cloud服务器又涨价了"));
        assert!(!terms[0].heard[0].trusted());
        // 再改回一次：删掉这种写法
        reverted_into(&mut terms, "Claude 账单", "Cloud 账单");
        assert!(terms[0].heard.is_empty());
        // 跟词条无关的修改：不动
        let mut terms = vec![term(1, "Claude", &["Cloud"])];
        assert!(!reverted_into(&mut terms, "我们明天开会", "我们后天开会"));
        assert!(!reverted_into(&mut terms, "用 Claude 写", "用 Claude Code 写"));
    }

    #[test]
    fn scores_decay() {
        let mut t = term(1, "Tauri", &[]);
        t.bump(2.0, 0);
        assert!((t.score_at(HALF_LIFE as u64) - 1.0).abs() < 0.01);
        t.bump(1.0, HALF_LIFE as u64);
        assert!((t.score_at(HALF_LIFE as u64) - 2.0).abs() < 0.01);
    }

    /// 超出上限：删现在分数最低的自动学习词条，手动添加的再久没用也留着
    #[test]
    fn prunes_lowest_scores() {
        let entry = |id: u64, manual: bool, score: f32, scored_at: u64| Term { manual, score, scored_at, ..term(id, &format!("T{id}"), &[]) };
        let day = 24 * 3600;
        // 3 号分数高但很久以前；4 号刚学到
        let mut terms = vec![entry(1, false, 2.0, 100 * day), entry(2, true, 0.0, 0), entry(3, false, 8.0, 0), entry(4, false, 2.0, 120 * day)];
        let removed = prune(&mut terms, 2, 120 * day);
        assert_eq!(removed, 1);
        assert_eq!(terms.iter().map(|t| t.id).collect::<Vec<_>>(), [1, 2, 4]);
        assert_eq!(prune(&mut terms, 2, 120 * day), 0);
    }
}
