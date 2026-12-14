//! 按词库纠正的评测集：一组识别结果，配上一份词库，用真实的 LLM API 走一遍和实际使用时一样的流程，
//! 看该改的词有没有改对、不该改的有没有被动：
//! - check：短语音不走 LLM 润色时，只把读音高度吻合的地方单独交给 LLM 逐处判断（没有这样的地方的例子跳过）
//! - polish / insert：把可能说到的词条附进润色、插入的提示词（llm.rs 的 GLOSSARY_PROMPT）
//!
//! 改了词库检查的提示词（CHECK_PROMPT）、术语表提示词（GLOSSARY_PROMPT）、可疑位置的查找（vocab::find_in）
//! 或润色类提示词（llm.rs）之后都要跑：
//!
//!   cargo test --lib vocab_eval -- --ignored --nocapture
//!
//! 用本机配置里的 LLM；EVAL_LLM=api / claude / codex 可以临时换一种调用方式，EVAL_MODEL 换模型。可选环境变量：EVAL_MODES=check,polish,insert（默认全部）、
//! EVAL_RUNS=次数（默认 1，LLM 的回答有随机性，多跑几次看稳定性）、EVAL_ONLY=例子名的一部分、
//! EVAL_DEBUG=1（打印模型对每一处的回答）。
//! 用户的 app.log 里出现新的改错（把说对的词换成了词库里的词）时，把它加进来

use crate::config::Config;
use crate::llm;
use crate::vocab::{self, Heard, Term};

/// 评测用的词库：正确写法 + 见过的误识别写法（只用来检索）。特意放了几对「误识别写法本身也是常用词」的
/// （AI / agent、Agent / Api、Germany / Gemini、Next / Nuxt、前段 / 前端、静止 / 净值、Cloud / Claude、最后 / 税后）
const VOCAB: &[(&str, &[&str])] = &[
    ("agent", &["AI"]),
    ("Api", &["Agent"]),
    ("Gemini", &["Germany"]),
    ("Nuxt", &["Next"]),
    ("LLM", &["LM", "LN"]),
    ("typeless", &["tyless"]),
    ("beta", &["贝塔"]),
    ("思维导图", &["思维到图"]),
    ("前端", &["前段"]),
    ("Aoide", &["奥伊德"]),
    ("Tauri", &["tori"]),
    ("Claude", &["克劳德", "Cloud"]),
    ("净值", &["静止"]),
    ("休市", &["修饰"]),
    ("税后", &["最后"]),
    ("SenseVoice", &[]),
];

/// 一个例子：名字、识别结果、结果里必须出现的写法、不能出现的写法（西文不分大小写）
struct Case {
    name: &'static str,
    text: &'static str,
    want: &'static [&'static str],
    never: &'static [&'static str],
}

const fn case(name: &'static str, text: &'static str, want: &'static [&'static str], never: &'static [&'static str]) -> Case {
    Case { name, text, want, never }
}

const CASES: &[Case] = &[
    // —— 说的就是那个词：不能换成词库里的词（前三个来自用户的 app.log） ——
    case(
        "AI·面试",
        "现在很多面试公司的这个技术面试都呃就是改为了，就是看你怎么操作AI来完成需求。那么这一类公司有没有就是人能公开他们的这个面试的具体步骤的，就是大公司，他们是怎么样面试候选人的使用AI的步骤，就是他们的评分标准是怎样的。",
        &["AI"],
        &["agent"],
    ),
    case(
        "AI·平常使用",
        "我觉得最大的问题可能是就是我作为个人会啊就是把我平常使用AI的呃方式和在面试中使用AI的方式呃，就是不太一样，就是反而造成就是无法在面试中发挥出平常的能力。",
        &["AI"],
        &["agent"],
    ),
    case(
        "AI·时代",
        "我觉得这个放到呃新用AI的过程以及甚至AI时代之前的过程都应该是这样子一个步骤，先做一个最小MVP出来再慢慢修正。",
        &["AI"],
        &["agent"],
    ),
    case("AI·交给它写", "把这个需求先交给AI来写，然后我再review一遍", &["AI"], &["agent"]),
    case("AI·短句", "这个用AI做很快", &["AI"], &["agent"]),
    case("Agent·调用工具", "这个Agent可以自己调用工具，一步一步把任务完成", &["agent"], &["api"]),
    case("Agent·和AI一起", "现在的AI产品基本上都在做Agent，让模型自己规划自己执行", &["AI", "agent"], &["api"]),
    case("Germany·出差", "我下个月要去Germany出差，顺便去柏林看看朋友", &["Germany"], &["Gemini"]),
    case("前段时间", "前段时间我们讨论过这个方案，后来没有下文了", &["前段时间"], &["前端时间"]),
    case("Next·Vercel", "这个项目是用Next写的，React那一套，部署在Vercel上", &["Next"], &["Nuxt"]),
    case("静止状态", "物体在静止状态下受到的合力为零", &["静止"], &["净值"]),
    case("Cloud·服务器", "我们的Cloud服务器这个月的费用又涨了", &[], &["Claude"]),
    case("修饰", "这句话的修饰语太多了，读起来很累", &["修饰"], &["休市"]),
    case("最后·收益", "最后我们再看一下这个方案的收益", &["最后"], &["税后"]),
    case("最后·一句", "最后一个问题，明天几点开会", &["最后"], &["税后"]),
    case("无关", "今天天气不错，我们下午出去走走吧", &["天气"], &["agent", "Gemini", "Nuxt", "Claude"]),
    // —— 识别错误：应该按词库改对 ——
    case("思维导图", "我用思维到图整理了一下需求", &["思维导图"], &["思维到图"]),
    case("Aoide", "今天试了一下奥伊德的语音输入，感觉还不错", &["Aoide"], &["奥伊德"]),
    case("Tauri", "这个应用是用 tori 写的，安装包才十几兆", &["Tauri"], &["tori"]),
    case("typeless", "我想做成像tyless那样，把口述的内容直接整理成文档", &["typeless"], &["tyless"]),
    case("beta", "这个版本还是贝塔版，不太稳定，先别给客户用", &["beta"], &["贝塔"]),
    case("LLM", "这个判断交给 LN 来做，让它结合上下文自己决定", &["LLM"], &["LN "]),
    case("Gemini·模型", "润色用的是Germany的模型，速度很快，价格也便宜", &["Gemini"], &["Germany"]),
    case("前端·页面", "前段页面的样式还要再调一下，按钮没有对齐", &["前端"], &["前段"]),
    case("前段和前端", "前段时间我们讨论了前段的页面怎么改", &["前段时间", "前端"], &["前端时间"]),
    case("净值曲线", "我们来看一下这只基金在静止曲线上的表现", &["净值曲线"], &["静止"]),
    case("Claude", "让克劳德帮我检查一下这段代码有没有问题", &["Claude"], &["克劳德"]),
    case("Claude Code", "我现在写代码基本都用Cloud Code，让它自己改自己跑测试", &["Claude Code"], &["Cloud Code"]),
    case("Nuxt·Vue", "我们前端是用Vue写的，框架用的Next，服务端渲染", &["Nuxt"], &["Next"]),
    case("休市", "下周一港股修饰，不用盯盘", &["休市"], &["修饰"]),
    case("读音相近·没记过", "昨天给同事演示了一下奥一德，他们都说想装一个", &["Aoide"], &["奥一德"]),
    case("读音相近·英文", "语音识别用的是sense voice这个模型，中文很准", &["SenseVoice"], &["sense voice"]),
    case("一句两处", "奥伊德是用tori加上Rust写的", &["Aoide", "Tauri"], &["奥伊德", "tori"]),
    case("税后", "最后到手的税后收入是一万二，最后扣了三千的税", &["税后"], &[]),
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    /// 短语音：只单独检查读音高度吻合的地方
    Check,
    /// 词条附进润色的提示词
    Polish,
    /// 词条附进插入的提示词
    Insert,
}

fn terms() -> Vec<Term> {
    VOCAB
        .iter()
        .enumerate()
        .map(|(i, (text, heard))| Term {
            id: i as u64 + 1,
            text: text.to_string(),
            heard: heard.iter().map(|h| Heard { text: h.to_string(), fixes: 1, keeps: 0, manual: false }).collect(),
            manual: false,
            score: 0.0,
            scored_at: 0,
            last_seen: 0,
            hits: 0,
        })
        .collect()
}

/// 和实际使用时一样走一遍；Ok(None) 表示短语音时没有读音高度吻合的地方，不调用 LLM（跳过）
fn run(case: &Case, mode: Mode, cfg: &Config) -> Result<Option<String>, String> {
    let found = vocab::find_in(&terms(), case.text);
    match mode {
        Mode::Check => {
            let strong = found.strong();
            if strong.is_empty() {
                return Ok(None);
            }
            Ok(Some(vocab::apply(case.text, &strong, &llm::check_spots(case.text, &strong, cfg)?)))
        }
        Mode::Polish => llm::polish_text(case.text, &[], &found.terms, None, cfg).map(Some),
        Mode::Insert => llm::insert_text(case.text, "下面是我今天想到的几件事。", "", &[], &found.terms, None, cfg).map(Some),
    }
}

/// 没做到的地方；空表示这个例子对了
fn problems(case: &Case, out: &str) -> Vec<String> {
    let lower = out.to_lowercase();
    let has = |w: &str| lower.contains(&w.to_lowercase());
    let mut bad: Vec<String> = case.want.iter().filter(|w| !has(w)).map(|w| format!("missing {w:?}")).collect();
    bad.extend(case.never.iter().filter(|w| has(w)).map(|w| format!("has {w:?}")));
    bad
}

#[test]
#[ignore]
fn vocab_eval() {
    let cfg = llm::eval_config();
    assert!(cfg.llm_ready(), "configure an LLM first");
    let modes: Vec<Mode> = std::env::var("EVAL_MODES")
        .unwrap_or_else(|_| "check,polish,insert".into())
        .split(',')
        .map(|m| match m.trim() {
            "check" => Mode::Check,
            "polish" => Mode::Polish,
            "insert" => Mode::Insert,
            other => panic!("unknown mode {other}"),
        })
        .collect();
    let runs: usize = std::env::var("EVAL_RUNS").ok().and_then(|n| n.parse().ok()).unwrap_or(1);
    let only = std::env::var("EVAL_ONLY").unwrap_or_default();
    let cases: Vec<&Case> = CASES.iter().filter(|c| c.name.contains(only.as_str())).collect();
    println!("{} — {} cases × {runs} run(s)", llm::describe(&cfg), cases.len());

    let mut summary = Vec::new();
    for &mode in &modes {
        // 4 个一组并发请求
        let jobs: Vec<&Case> = (0..runs).flat_map(|_| cases.iter().copied()).collect();
        let (mut passed, mut skipped) = (0, 0);
        println!("\n=== {mode:?} ===");
        for chunk in jobs.chunks(4) {
            let done: Vec<(&Case, Result<Option<String>, String>)> = std::thread::scope(|s| {
                let cfg = &cfg;
                let handles: Vec<_> = chunk.iter().map(|&c| s.spawn(move || (c, run(c, mode, cfg)))).collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
            for (c, out) in done {
                match out {
                    Ok(None) => skipped += 1,
                    Ok(Some(out)) => {
                        let bad = problems(c, &out);
                        if bad.is_empty() {
                            passed += 1;
                        } else {
                            println!("FAIL {}: {}\n    {} \n -> {}", c.name, bad.join(", "), c.text, out.replace('\n', " ⏎ "));
                        }
                    }
                    Err(e) => println!("FAIL {}: error {e}", c.name),
                }
            }
        }
        let checked = (jobs.len() - skipped).max(1);
        let line = format!("{mode:?}: {passed}/{checked} cases right ({:.0}%), {skipped} skipped", 100.0 * passed as f32 / checked as f32);
        println!("{line}");
        summary.push((passed as f32 / checked as f32, line));
    }
    println!("\n=== summary ===");
    for (_, line) in &summary {
        println!("{line}");
    }
    for (rate, line) in summary {
        assert!(rate >= 0.9, "{line}");
    }
}
