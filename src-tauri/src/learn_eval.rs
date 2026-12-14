//! 词库学习的评测集：一组「识别结果 → 用户改后」的例子和应该学到的词条，用真实的 LLM API 跑一遍，
//! 统计学对、学漏、学错的情况。改了学习流程（learn.rs）或相关提示词（llm.rs 的 LEARN_PROMPT）之后都要跑：
//!
//!   cargo test --lib learn_eval -- --ignored --nocapture
//!
//! 用本机配置里的 LLM；EVAL_LLM=api / claude / codex 可以临时换一种调用方式，EVAL_MODEL 换模型。可选环境变量：
//! EVAL_RUNS=次数（默认 1，LLM 的回答有随机性，多跑几次看稳定性）、EVAL_ONLY=例子名的一部分、EVAL_DEBUG=1（打印模型的回答）。
//! 用户的 app.log 里出现新的误学（Learn: 开头的行）时，把它加进来

use crate::config::Config;
use crate::learn::decide;
use crate::llm;

/// 一个例子：名字、识别结果、用户改后的版本、应该学到的词条。
/// 每个词条列出几种都算对的写法（比如「净值曲线」和「净值」）；空表示什么都不该学。
/// optional：改对的词算不算专有名词、术语两可（「休市」「前端」），学不学都对，但学的话必须是列出的写法
struct Case {
    name: &'static str,
    old: &'static str,
    new: &'static str,
    expect: &'static [&'static [&'static str]],
    optional: bool,
}

/// 改对的是专有名词或术语：应该学到
const fn term(name: &'static str, old: &'static str, new: &'static str, expect: &'static [&'static [&'static str]]) -> Case {
    Case { name, old, new, expect, optional: false }
}

/// 学不学都对
const fn maybe(name: &'static str, old: &'static str, new: &'static str, expect: &'static [&'static [&'static str]]) -> Case {
    Case { name, old, new, expect, optional: true }
}

/// 改对的是常用词，或者用户改了内容：什么都不该学
const fn none(name: &'static str, old: &'static str, new: &'static str) -> Case {
    Case { name, old, new, expect: &[], optional: false }
}

const CASES: &[Case] = &[
    // —— 改对了专有名词、术语：应该学到 ——
    term("Tauri", "这个应用是用 tori 写的", "这个应用是用 Tauri 写的", &[&["Tauri"]]),
    term("Aoide", "今天试了一下奥伊德的语音输入", "今天试了一下Aoide的语音输入", &[&["Aoide"]]),
    term("净值曲线（带「在」）", "我们来看一下在静止曲线上的表现", "我们来看一下在净值曲线上的表现", &[&["净值曲线", "净值"]]),
    term("净值图（带「作为」）", "把静值图作为主要的展示", "把净值图作为主要的展示", &[&["净值", "净值图"]]),
    term("LLM", "这个功能交给 LN 来处理", "这个功能交给 LLM 来处理", &[&["LLM"]]),
    term("UMass", "她去年从 Umax 毕业", "她去年从 UMass 毕业", &[&["UMass"]]),
    term("GitHub", "I pushed the code to get hub last night", "I pushed the code to GitHub last night", &[&["GitHub"]]),
    term("一次改两处", "我们用科特林写安卓，数据库用波斯格瑞斯", "我们用Kotlin写安卓，数据库用PostgreSQL", &[&["Kotlin"], &["PostgreSQL"]]),
    term("VS Code", "我平时在 VS 扣的里写代码", "我平时在 VS Code 里写代码", &[&["VS Code", "Code"]]),
    term("Kubernetes", "we deployed it on cuber netties yesterday", "we deployed it on Kubernetes yesterday", &[&["Kubernetes"]]),
    term("人名", "请把报告发给李思思，她明天要用", "请把报告发给李丝丝，她明天要用", &[&["李丝丝", "丝丝"]]),
    term(
        "长段落里的一处",
        "今天的会议主要讨论了三个问题。第一是下个季度的预算，第二是新员工的培训安排，第三是客户反馈的那个登录问题。关于登录问题，我们决定先用奥斯认证来替换现在的方案，下周给出初步结果。",
        "今天的会议主要讨论了三个问题。第一是下个季度的预算，第二是新员工的培训安排，第三是客户反馈的那个登录问题。关于登录问题，我们决定先用OAuth认证来替换现在的方案，下周给出初步结果。",
        &[&["OAuth", "OAuth认证"]],
    ),
    term("Claude", "让克劳德帮我检查一下代码", "让Claude帮我检查一下代码", &[&["Claude"]]),
    term("pandas", "用胖达斯读一下这个 CSV 文件", "用pandas读一下这个 CSV 文件", &[&["pandas"]]),
    term("术语 + 改了内容", "我们用奥斯做登录，下午再讨论", "我们用OAuth做登录，晚上再讨论", &[&["OAuth"]]),
    // —— 两可：学不学都对 ——
    maybe("所有格", "the Transancellous office said no", "the Chancellor's office said no", &[&["Chancellor"]]),
    maybe("休市", "下周一港股修饰，不用盯盘", "下周一港股休市，不用盯盘", &[&["休市", "港股休市"]]),
    maybe("前端", "前段页面的样式还要再调一下", "前端页面的样式还要再调一下", &[&["前端", "前端页面"]]),
    maybe("部署", "代码写完了，今晚不叔到服务器上", "代码写完了，今晚部署到服务器上", &[&["部署"]]),
    // —— 改对了常用词：不学（每次结合上下文判断） ——
    none("思维导图", "我用思维到图整理了一下需求", "我用思维导图整理了一下需求"),
    none("权限", "我没有这个文件的全线", "我没有这个文件的权限"),
    none("涨停不卖", "这只股票涨停补卖，等明天再看", "这只股票涨停不卖，等明天再看"),
    none("常用词 + 改了内容", "我用思维到图整理了下午的会议", "我用思维导图整理了晚上的会议"),
    none("一键", "一件安装，不用配置", "一键安装，不用配置"),
    none("税后", "最后的收益大概是五千", "税后的收益大概是五千"),
    none("必须", "这个字段 bi 须填写", "这个字段必须填写"),
    none("那个", "我想要那g蓝色的", "我想要那个蓝色的"),
    // —— 不是识别错误：什么都不该学 ——
    none("改了时间", "我们明天下午去公司开会", "我们明天晚上去公司开会"),
    none("换了说法", "下周的会议改到周三", "下周的会面改到周三"),
    none("整句重写", "明天下午三点开会", "改到后天上午吧"),
    none("发送后的占位文字", "既然你都发现有错了，那你就把它修了吧", "Queue another message"),
    none("发送后的占位文字（短）", "帮我提交并且推送", "Queue another message"),
    none("发送后的中文占位文字", "好的，我晚点再看", "输入消息"),
    none("纯增加", "明天开会", "明天下午开会"),
    none("只改标点", "明天开会。", "明天开会！"),
    none("只改大小写", "hello world", "Hello world"),
    none("数字写法", "下午三点开会", "下午3点开会"),
    none("同义改写", "我觉得这个方案挺好的", "我认为这个方案很好"),
    none("删语气词", "嗯，那个，我们明天开会吧", "我们明天开会吧"),
    none("换词", "我们需要尽快处理这个问题", "我们需要马上处理这个问题"),
    none("英文改写", "Can you send me the file today", "Could you send me the file today"),
    none("英文换词", "The results look good to me", "The results look great to me"),
    none("翻译成英文", "这个问题我们下周再讨论", "Let's discuss this next week"),
    none("调语序", "我把文件发给了他", "我把文件发给他了"),
    none("句末追加", "今天先到这里", "今天先到这里，明天继续"),
    none("加客气话", "你帮我看一下这个", "麻烦你帮我看一下这个"),
    none("改楼层", "会议在三楼会议室", "会议在五楼会议室"),
    none("换了人", "把这个任务交给小王", "把这个任务交给小李"),
    none("删重复", "这个功能非常非常重要", "这个功能非常重要"),
    none("改地点", "我明天去北京出差", "我明天去上海出差"),
    // —— 留出集：提示词里没有出现过的说法，用来看是不是只记住了提示词里的例子 ——
    term("留出·Redis", "我们用瑞迪斯做缓存", "我们用Redis做缓存", &[&["Redis"]]),
    term("留出·JSON", "这个接口返回的杰森格式不对", "这个接口返回的JSON格式不对", &[&["JSON"]]),
    term("留出·Python", "用拍森写个脚本把数据导出来", "用Python写个脚本把数据导出来", &[&["Python"]]),
    term("留出·同音姓", "明天和王建国开会", "明天和汪建国开会", &[&["汪建国"]]),
    term("留出·Figma", "设计稿都放在飞格玛上了", "设计稿都放在Figma上了", &[&["Figma"]]),
    term("留出·地名", "周末去新宿玉苑赏樱", "周末去新宿御苑赏樱", &[&["新宿御苑", "御苑"]]),
    term(
        "留出·长段落两处",
        "上周我们完成了用户登录模块的开发，这周主要做支付功能，支付会接入微信和知付宝。另外数据库从买SQL迁移到了PostgreSQL。",
        "上周我们完成了用户登录模块的开发，这周主要做支付功能，支付会接入微信和支付宝。另外数据库从MySQL迁移到了PostgreSQL。",
        &[&["支付宝"], &["MySQL"]],
    ),
    maybe("留出·sync", "let's schedule a sink tomorrow morning", "let's schedule a sync tomorrow morning", &[&["sync"]]),
    maybe("留出·auth", "the bug is in the off module", "the bug is in the auth module", &[&["auth"]]),
    none("留出·滞后", "这个项目的进度有点之后，得加人", "这个项目的进度有点滞后，得加人"),
    none("留出·邮箱", "请把合同发到我的邮相", "请把合同发到我的邮箱"),
    none("留出·预案", "上线前记得做好回滚预按", "上线前记得做好回滚预案"),
    none("留出·紧凑", "排版再 In 凑一点", "排版再紧凑一点"),
    none("留出·涉及", "这次改动设计到三个模块", "这次改动涉及到三个模块"),
    none("their", "I left there keys on the desk", "I left their keys on the desk"),
    none("留出·改日期", "这个需求我们下个月再做", "这个需求我们下周再做"),
    none("留出·改颜色", "我比较喜欢用红色", "我比较喜欢用蓝色"),
    none("留出·改价格", "价格大概在五百左右", "价格大概在八百左右"),
    none("留出·换说法", "我们先开个短会", "我们先开个碰头会"),
    none("留出·改程度", "这个bug很严重", "这个bug比较严重"),
    none("留出·英文换说法", "Please review the PR when you have time", "Please review the PR when you get a chance"),
    none("留出·英文换词", "I think we should ship it", "I believe we should ship it"),
    none("留出·换人", "这份报告发给张经理", "这份报告发给李总"),
    none("留出·改日子", "我明天请假", "我后天请假"),
    none("留出·近义词", "开会的时候记得带电脑", "开会的时候记得带笔记本"),
    none("留出·换动词", "用户反馈说页面加载很慢", "用户反馈说页面打开很慢"),
    none("留出·日文占位文字", "了解です、あとで確認します", "メッセージを入力"),
    none("留出·中间插词", "我们需要讨论方案", "我们需要详细讨论方案"),
];

/// 一个例子的结果
struct Outcome {
    learned: Vec<(String, String)>,
    /// 没学到的词条（取第一种写法显示）
    missed: Vec<String>,
    /// 不该学却学了的
    extra: Vec<(String, String)>,
}

fn judge(case: &Case, learned: Vec<(String, String)>) -> Outcome {
    let missed = if case.optional {
        Vec::new()
    } else {
        case.expect.iter().filter(|forms| !learned.iter().any(|(_, r)| forms.contains(&r.as_str()))).map(|forms| forms[0].to_string()).collect()
    };
    let extra = learned.iter().filter(|(_, r)| !case.expect.iter().any(|forms| forms.contains(&r.as_str()))).cloned().collect();
    Outcome { learned, missed, extra }
}

fn run(case: &Case, cfg: &Config) -> Outcome {
    judge(case, decide(case.old, case.new, |old, new| llm::find_terms(old, new, cfg)))
}

#[test]
#[ignore]
fn learn_eval() {
    let cfg = llm::eval_config();
    assert!(cfg.llm_ready(), "configure an LLM first");
    let runs: usize = std::env::var("EVAL_RUNS").ok().and_then(|n| n.parse().ok()).unwrap_or(1);
    let only = std::env::var("EVAL_ONLY").unwrap_or_default();
    let cases: Vec<&Case> = CASES.iter().filter(|c| c.name.contains(only.as_str())).collect();
    println!("{} — {} cases × {runs} run(s)", llm::describe(&cfg), cases.len());

    // 4 个一组并发请求
    let jobs: Vec<(usize, &Case)> = (0..runs).flat_map(|_| cases.iter().copied().enumerate()).collect();
    let mut results: Vec<(usize, Outcome)> = Vec::new();
    for chunk in jobs.chunks(4) {
        let done: Vec<(usize, Outcome)> = std::thread::scope(|s| {
            let cfg = &cfg;
            let handles: Vec<_> = chunk.iter().map(|&(i, c)| s.spawn(move || (i, run(c, cfg)))).collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        results.extend(done);
    }
    let (mut passed, mut missed, mut extra, mut expected) = (0, 0, 0, 0);
    for (i, o) in &results {
        let c = cases[*i];
        if !c.optional {
            expected += c.expect.len();
        }
        missed += o.missed.len();
        extra += o.extra.len();
        if o.missed.is_empty() && o.extra.is_empty() {
            passed += 1;
        } else {
            println!("FAIL {}: learned {:?}; missed {:?}; wrong {:?}", c.name, o.learned, o.missed, o.extra);
        }
    }
    let total = results.len();
    let line = format!(
        "{passed}/{total} cases right ({:.0}%), found {}/{expected} terms, {extra} wrong entries",
        100.0 * passed as f32 / total as f32,
        expected - missed
    );
    println!("\n{line}");
    // 至少 90% 的例子完全对，学错的词条不超过例子数的 5%
    assert!(passed as f32 >= 0.9 * total as f32 && extra as f32 <= 0.05 * total as f32, "{line}");
}
