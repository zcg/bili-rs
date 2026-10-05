//! 弹幕合并引擎（pakku.js 思路的 Rust 实现，源自 PiliNara `lib/utils/danmaku_merge/`）
//!
//! ## 它解决什么真实问题
//!
//! 刷屏弹幕（同一句话被几十上百人重复发送）会挤满屏幕、遮挡画面。上游
//! PiliPlus 的做法只是**同一 6 分钟分段内按文本计数**（`content` 建 HashMap
//! 累加），既没有时间窗（隔着 5 分钟的两条"哈哈哈哈"会并成一条）、也不做
//! 相似度（"这话说得对"与"这话说的对"不合并）、更不会把合并结果的时间点
//! 落在簇内合适位置。本模块把这块换成完整实现，四条能力：
//!
//! 1. **时间窗聚类**：只有落在同一 `window_ms` 窗口内的相似弹幕才会合并；
//! 2. **五级相似判定**：精确 → 字符频次距离 → **拼音（谐音）** → 2-gram 余弦
//!    （顺序与 PiliNara `similarity_matcher.dart:16-80` 逐条对齐）；
//! 3. **代表弹幕选取**：条数取簇大小，时间取簇内百分位（默认 20%），
//!    文本取簇内最高频——避免"永远取簇首"导致合并后的弹幕偏早出现；
//! 4. **模式分桶**：滚动/顶部/底部/高级/字幕互不合并（`cross_mode=false`）。
//!
//! ## 移植范围与来源
//!
//! 纯算法层，**无框架依赖**，逐条对应 PiliNara 的
//! `normalizer.dart` / `similarity_matcher.dart` / `clusterer.dart` /
//! `models.dart`。刻意**未移植**的部分（各自原因）：
//!
//! - **拼音词典**（`pinyin_encoder.dart` + `assets/danmaku_merge/pinyin_dict.txt`）：
//!   那份资产源自 pakku.js 的 **GPL-3.0** 词典。本模块**不引入它**，改用
//!   `pinyin` crate（MIT）的无声调全拼实现同一级判定——两者语义一致、实现不同，
//!   差异见 [`pinyin_tokens`] 的说明。
//! - **worker isolate / Protobuf IPC**（`worker_client.dart`）：那是 Dart 侧
//!   为了"算弹幕不卡 UI 线程"做的跨 isolate 搬运，Rust 侧由调用方决定放在
//!   哪个线程（本模块是纯同步函数，无框架状态，可任意线程调用）。
//! - **段边界窥视（next-chunk prefix）**：依赖"分段下载器"的上下文，属宿主
//!   职责；本模块只处理被喂进来的条目序列。
//!
//! ## 与 pakku.js 的已知差异（诚实声明，不是疏漏）
//!
//! - 相似度**不需要编辑距离 DP**：pakku 的 C++ 实现用频次差 O(n) 近似，
//!   PiliNara 照搬，本模块同样照搬（见 [`char_distance`]）。
//! - 短句阈值**按长度比例放宽**（[`MergeParams::max_distance_for`]）：固定
//!   阈值会把"对"/"对呀"这种短句判成不同——它们长度差占比很大。
//! - 拼音级用**完整音节**（`pinyin` crate）而不是 pakku 的声母分组 id：
//!   后者的 `pinyin_dict.txt` 实际只有 33 个 id（id=52 覆盖 302 个 sh/ch 系
//!   汉字），粒度粗到"吃饭"与"池放"同型。本模块更细，误合并更少，
//!   而"同音不同字"（这一级真正要抓的）照旧命中。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use pinyin::ToPinyin;
use std::hash::Hash;

/// 一条弹幕：算法用得到的字段 + 宿主转发给播放内核的发送者元数据。
///
/// 字段语义来自 B 站 `DmSegMobileReply` protobuf（与 PiliNara `models.dart`
/// 的 element 同源）：
/// - `progress`：出现时间（毫秒）；
/// - `mode`：1/2/3 滚动，4 底部，5 顶部，6 逆向，7 高级，8 代码，9 BAS；
/// - `pool`：0 普通，1 字幕，2 特殊；
/// - `fontsize`：原始字号（25 = 标准），用于高能曲线的权重；
/// - `color`：十进制 RGB。
///
/// 末尾三个字段**不参与合并算法**（本模块的任何判定都不读它们），它们是为
/// "宿主 → 播放内核"那条链路留的：Erika 的 `DanmakuItem` 用它们跑用户级屏蔽
/// 规则（`<标识>` 精确匹配 `user_id`、`[用户名]` 匹配 `user_name` 子串、
/// `level:` 看 `user_level`，见 Erika `danmaku/rules.rs:360-374`）。宿主的原始
/// 条目一旦在这里丢掉它们，规则就永远命中不了——所以合并引擎把它们**当作
/// 普通字段原样搬运**，不做任何加工（见 [`Cluster::finish`] 的取舍说明）。
#[derive(Debug, Clone, PartialEq)]
pub struct Danmaku {
    pub id: i64,
    pub progress_ms: i64,
    pub mode: i32,
    pub pool: i32,
    pub fontsize: i32,
    pub color: u32,
    pub content: String,
    /// 发送者标识（B 站点播 XML 的 `p` 第 7 段，bpi-rs 解析为 `user_hash`）。
    ///
    /// **空串 = 该来源不提供此字段**（不是"未知用户的占位值"）：内核据此跳过
    /// `<标识>` 规则（`!item.user_id.is_empty()` 守卫），空串与"没有"同义。
    /// 内核只做**原样字符串精确比较**，所以这里必须填来源给的 hash 本身——
    /// 拿数值 uid / mid 冒充会让规则永远不命中。
    pub user_id: String,
    /// 发送者用户名。**空串 = 该来源不提供**（B 站点播 XML 的 `p` 里没有用户名，
    /// 只有 hash；用户名只在直播、JSON 等来源里出现）。
    pub user_name: String,
    /// 发送者等级。**0 = 未知 / 该来源不提供**：内核在 0 时跳过 `level:` 规则
    /// （Erika `danmaku/rules.rs` 里 `if !self.level.is_empty() && item.user_level > 0`
    /// 的守卫——按表达式引用，不写行号以免漂移）。
    ///
    /// 不要用别的字段凑这个数：XML `p` 第 9 段（bpi-rs 解析成 `block_level`、
    /// 注释写作"屏蔽等级"，`bpi-rs/src/danmaku/danmaku_xml.rs:24`）**不是发送者
    /// 属性**——真实弹幕样本里同一个 `user_hash` 的多条弹幕该值并不相同
    /// （`bpi-rs/tests/contracts/danmaku/xml-read/list-so` 的 307 条样本中
    /// `700665d9` 的 13 条、`f4dbdf21` 的 12 条各不相同）。
    pub user_level: u32,
}

/// 合并参数（默认值照搬 PiliNara `storage_pref.dart:741-786`）。
#[derive(Debug, Clone, PartialEq)]
pub struct MergeParams {
    /// 时间窗（毫秒）。默认 20000（PiliNara 设置页范围 5~40s）。
    pub window_ms: i64,
    /// 字符距离上限。默认 5（设置页预设 0/3/5/8）。
    pub max_distance: i32,
    /// 2-gram 余弦阈值（**小于等于它都算相似**，默认 45，
    /// 设置页预设 101/60/45/30；>100 等于关闭该级判定）。
    pub max_cosine: i32,
    /// 代表弹幕取簇内第 `percent%` 位的时间。默认 20。
    pub representative_percent: u32,
    /// 是否跨模式合并。默认 false（同模式才合并）。
    pub cross_mode: bool,
    /// **拼音（谐音）级**：把文本转成音节序列再比一次距离。
    ///
    /// 默认 true（PiliNara `storage_pref.dart:758-759` 的
    /// `mergeDanmakuUsePinyin` 默认 true；它的设置页文案是"识别谐音弹幕"）。
    /// 关掉后判定只剩 精确 → 字符距离 → 余弦 三级。
    pub use_pinyin: bool,
    /// 跳过 pool=1 的字幕弹幕。默认 true。
    pub skip_subtitle: bool,
    /// 跳过 mode=7 的高级弹幕。默认 true。
    pub skip_advanced: bool,
    /// 跳过 mode=4 的底部弹幕。默认 false。
    pub skip_bottom: bool,
    /// 合并后是否放大字号（倍率 = `enlarge_rate`，默认开启）。
    pub enlarge: bool,
    /// **放大门槛**：簇内条数 **严格大于** 它才放大（否则倍率 = 1.0）。
    ///
    /// 默认 **5**（pakku `pakkujs/core/post_combine.ts:13-15` 的
    /// `count <= 5 ? 1 : ln(count)/ln(5)` —— 门槛与对数底都是写死的 5，
    /// **本文件引用的 `post_combine.ts` 行号均基于该文件的 401 行版本**，
    /// 见 `docs/research/pakku-port-spec.md` §1.10；它的用户文档原话是
    /// "超过 5 条弹幕被合并后字号将相应变大"）。PiliNara 把这两个数改成了
    /// 7/7（`storage_pref.dart:782-786`）——本项目按"原样复刻 pakku"取 5/5，
    /// 但字段保持可配（PiliNara 的设置页有这两个滑杆：门槛 2~20、对数底 3~10）。
    ///
    /// 这一项**不是可选的润色**：没有它时 `ln(count)/ln(base)` 在 count 小时
    /// 会给出小于 1 的倍率，把"合并了 2 条"的弹幕缩到基准字号的三分之一——
    /// 方向与"合并越多字越大"相反。pakku 靠这个门槛把倍率钉在 1.0。
    pub enlarge_threshold: u32,
    /// 字号放大的对数底。默认 **5**（pakku 写死的 `MATH_LOG5`）。
    /// 越大曲线越平（PiliNara 设置页范围 3~10）。
    pub enlarge_log_base: f64,
    /// **条数标记的门槛**：`count > mark_threshold` 才加标记（默认 1 ⇒ 合并
    /// 2 条就标）。与放大门槛**互相独立**：门槛内不放大、但照样标条数
    /// （pakku `post_combine.ts:55-72` 的 `make_mark_meta` 两条分支：构造在
    /// `post_combine.ts:153`（`make_mark = make_mark_meta(config)`），真正调用在
    /// `build_text`（`post_combine.ts:104` 起）的 `post_combine.ts:113` / `117`）。
    pub mark_threshold: u32,
    /// 条数标记的形式（pakku `DANMU_SUBSCRIPT`，默认下标）。
    pub mark_style: CountMarkStyle,
    /// 条数标记的位置（pakku `DANMU_MARK`，默认前缀）。
    pub mark_position: CountMarkPosition,
    /// **模式提升**（pakku `MODE_ELEVATION`，默认 true）：簇内含底部（4）弹幕
    /// ⇒ 代表变底部；否则含顶部（5）⇒ 变顶部。
    ///
    /// 出处 `post_combine.ts:219-222`（`if(p.mode===4) max_mode=4; else if(p.mode===5
    /// && max_mode!==4) max_mode=5;`，底部优先）与 `post_combine.ts:229-230`
    /// （`if(config.MODE_ELEVATION) rep_dm.mode = max_mode;`）。作用：被集体刷屏的那句话**停在
    /// 固定位置**而不是滚过去，这正是"合并得越大越醒目"的第二半。
    ///
    /// ⚠️ **与 [`MergeParams::cross_mode`] 联动**：默认 `cross_mode=false` 时
    /// 分桶规则已经保证"同一簇内 mode 完全相同"，所以本项**不会产生任何效果**
    /// （pakku 那边 `cross_mode` 默认 true，所以它默认生效）。要让模式提升真正
    /// 起作用，必须同时把 `cross_mode` 打开——那会让滚动弹幕被提升成顶部/底部
    /// 固定弹幕，属明显的观感变化，本项目暂不默认开启（见 `pakku-port-spec.md`
    /// 的 D4/D5 两条差异表项）。
    pub mode_elevation: bool,
}

impl Default for MergeParams {
    fn default() -> Self {
        Self {
            window_ms: 20_000,
            max_distance: 5,
            max_cosine: 45,
            representative_percent: 20,
            cross_mode: false,
            use_pinyin: true,
            skip_subtitle: true,
            skip_advanced: true,
            skip_bottom: false,
            enlarge: true,
            // pakku 原版：门槛 5、对数底 5（PiliNara 是 7/7，见字段注释）
            enlarge_threshold: 5,
            enlarge_log_base: 5.0,
            mark_threshold: 1,
            mark_style: CountMarkStyle::Subscript,
            mark_position: CountMarkPosition::Prefix,
            mode_elevation: true,
        }
    }
}

/// 条数标记的形式（pakku `DANMU_SUBSCRIPT`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountMarkStyle {
    /// `₍₅₎文本` —— 下标数字（pakku 默认，`options.html:410-411` 的
    /// "数量标记显示成下标：`₍₂₎就像这样`，`[x2]而不是这样`"）
    Subscript,
    /// `[x5]文本` —— 包里自带的另一种形式，便于不支持下标字形的字体
    Bracketed,
}

/// 条数标记的位置（pakku `DANMU_MARK`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountMarkPosition {
    /// 前缀（pakku 默认，`'prefix'`）
    Prefix,
    /// 后缀（`'suffix'`）
    Suffix,
    /// 不加标记（`'off'`）——条数统计照常，只是不写进文本
    Off,
}

/// 字号基准（PiliNara 渲染层的 1.0 倍基准字号 15）。
///
/// **不是** B 站弹幕的源字号（那是 25，见 Erika `danmaku/typography.rs`）。
/// [`Merged::fontsize`] 以它为基准；宿主若按 pakku 的 `ceil(源字号 × 倍率)`
/// 落地（`api/video.rs::merged_to_item`），应当用 [`Merged::enlarge_rate`]。
pub const BASE_FONTSIZE: f64 = 15.0;

/// 合并结果里的一条（代表弹幕 + 条数）。
#[derive(Debug, Clone, PartialEq)]
pub struct Merged {
    /// 代表条目（**已按簇的代表位置改写 `progress_ms`/`content`**；开了
    /// [`MergeParams::mode_elevation`] 时 `mode` 也可能被提升为 4/5）。
    ///
    /// 发送者元数据（`user_id`/`user_name`/`user_level`）**不被改写**：恒为代表
    /// 位置那条自己的，不跨条目混合（理由见 `Cluster::finish` 的取舍说明）。
    pub item: Danmaku,
    /// 被合并进来的弹幕条数
    pub count: u32,
    /// 字号放大的倍率（`enlarge=false` 或未达门槛时为 1.0）。
    ///
    /// **宿主应当用它**：pakku 的落地是 `ceil(这条弹幕自己的源字号 × rate)`
    /// （`post_combine.ts:239`），倍率与源字号都在，宿主要乘的是它而不是别的。
    pub enlarge_rate: f64,
    /// 以 [`BASE_FONTSIZE`] 为基准的字号（`ceil(15 × enlarge_rate)`）。
    /// PiliNara 侧就是拿这个值当"元素字号"用（`view.dart:172` 再乘用户缩放）。
    pub fontsize: f64,
    /// 是否应显示条数标记（`count > mark_threshold`）
    pub show_count: bool,
}

// ===================== 一、文本归一化 =====================

/// 尾部标点集（PiliNara `normalizer.dart:5-28` 的 22 个符号，逐字对齐）。
///
/// **不含 `;` `:` `：` `；`**——这是原实现的既定取值，不要"补全"：补进来会
/// 让 `你好;` 与 `你好` 合并，而原版不合并（差异可见于真实弹幕样本）。
/// **含半角空格 U+0020**：句尾空格必须先剥掉，否则"哈哈哈 "与"哈哈哈"会因
/// 距离 1 而错过精确匹配。
const TRAILING_PUNCT: &[char] = &[
    '.', '。', ',', '，', '/', '?', '？', '!', '！', '…', '~', '～', '@', '^', '、', '+', '=',
    '-', '_', '♂', '♀', ' ',
];

/// 全角 → 半角映射：返回半角等价字符（无映射则 None）。
///
/// 覆盖两个区：
/// - `U+FF01..=U+FF5E` 全角 ASCII（`！`～`～`）→ 减 0xFEE0；
/// - `U+3000`（全角空格）→ 半角空格；`U+3001`/`U+3002`（、/。）→ `,`/`.`。
///
/// **为何包含 3001/3002**：它们是最常见的句读符号，若不折叠，一句中文里
/// 的"、"会与半角","判成不同字符，距离凭空 +1，中文长句因此更难合并。
fn to_halfwidth(c: char) -> Option<char> {
    let cp = c as u32;
    if (0xFF01..=0xFF5E).contains(&cp) {
        return char::from_u32(cp - 0xFEE0);
    }
    match cp {
        0x3000 => Some(' '),
        0x3001 => Some(','),
        0x3002 => Some('.'),
        _ => None,
    }
}

/// 是否需要剥掉首尾（C0/C1 控制字符与各类空白）。
fn is_strippable(c: char) -> bool {
    c.is_whitespace() || c.is_control()
}

/// 文本归一化：`"啊啊啊。！?" → "啊啊啊"`。
///
/// 流水线顺序（顺序本身是规格的一部分，换序会改变结果）：
/// 1. 去首尾控制字符/空白；
/// 2. 剥尾部标点（[`TRAILING_PUNCT`]）**再**去尾空白；
/// 3. 全角折半角；
/// 4. 每个字符转小写（ASCII 与 Unicode 都做）；
/// 5. 压缩连续空白为单空格；
/// 6. 删除**CJK 字符之间**的空格（"你 好"→"你好"）；
/// 7. 整串规整化：`^\d{2,}$` 且全同数字 → 五连写（`2333`→`23333`、
///    `6666`→`66666`）。
///
/// **兜底**：若第 2 步剥完变成空串，回退到"剥之前"的值——否则
/// `"。。。"` 会被归一化成空串，与所有空结果互相匹配。
pub fn normalize(text: &str) -> String {
    let mut s: String = text.trim_matches(is_strippable).to_string();
    let stripped = strip_trailing_punct(&s);
    if !stripped.trim().is_empty() {
        s = stripped;
        s = s.trim_end_matches(is_strippable).to_string();
    }
    let folded: String = s
        .chars()
        .map(|c| to_halfwidth(c).unwrap_or(c))
        .flat_map(char::to_lowercase)
        .collect();
    let collapsed = collapse_whitespace(&folded);
    let no_cjk_space = remove_cjk_inner_spaces(&collapsed);
    regularize_repeats(&no_cjk_space)
}

/// 剥掉末尾所有 [`TRAILING_PUNCT`] 字符（从右往左，直到遇到普通字符）。
fn strip_trailing_punct(s: &str) -> String {
    let trimmed = s.trim_end_matches(|c| TRAILING_PUNCT.contains(&c));
    trimmed.to_string()
}

/// 连续空白 → 单空格（制表/换行已在 fold 阶段之外，这里统一处理）。
fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !in_space {
                out.push(' ');
                in_space = true;
            }
        } else {
            out.push(c);
            in_space = false;
        }
    }
    out
}

/// 删除两个 CJK 字符之间的空格；与拉丁字母相邻的空格保留（"hello world"）。
fn remove_cjk_inner_spaces(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    for (i, c) in chars.iter().enumerate() {
        if *c == ' ' {
            let prev_cjk = i > 0 && is_cjk(chars[i - 1]);
            let next_cjk = i + 1 < chars.len() && is_cjk(chars[i + 1]);
            if prev_cjk && next_cjk {
                continue;
            }
        }
        out.push(*c);
    }
    out
}

/// 是否视作 CJK（汉字/日文假名/韩文音节）——只用于"空格是否该删"的判据。
fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3400..=0x4DBF      // 扩展 A
        | 0x4E00..=0x9FFF    // 基本区
        | 0xF900..=0xFAFF    // 兼容汉字
        | 0x3040..=0x30FF    // 平/片假名
        | 0xAC00..=0xD7AF    // 韩文音节
    )
}

/// 整串规整化：两个固定模式（与 PiliNara `normalizer.dart:161-167` 逐条对齐）。
///
/// - `^23{2,}$` → `23333`（"2" + ≥2 个"3"，长度不限：`2333`/`23333`/`233333`
///   都折叠到同一结果，从而互相合并）；
/// - `^6{3,}$` → `66666`（≥3 个"6"）。
///
/// **不扩展成"任意全同数字串"**：那会把 `888`/`88` 这类可能是有意义的
/// 数字弹幕（"88"=再见、"666"=赞）强行统一，属于超出原版语义的改动。
fn regularize_repeats(s: &str) -> String {
    let bytes = s.as_bytes();
    if bytes.len() >= 4 && bytes[0] == b'2' && bytes[1..].iter().all(|b| *b == b'3') {
        return "23333".to_string();
    }
    if bytes.len() >= 3 && bytes.iter().all(|b| *b == b'6') {
        return "66666".to_string();
    }
    s.to_string()
}

// ===================== 二、相似度判定 =====================

/// 已解析的条目（归一化文本 + 预计算表，热路径复用）。
///
/// 对应 PiliNara `models.dart:39-61` 的 `DanmakuPreparedText`
/// （`normalizedText` / `charLength` / `charCounts` / `gramCounts` /
/// `gramSelfDot`）。**缓存键是原始文本**（PiliNara 存在 isolate 级
/// `preparedTextCache`，见 `worker_entry.dart:28`）；Rust 侧不设全局缓存
/// ——调用方想复用就自己持有 [`Prepared`]（无全局可变状态，可任意线程使用）。
#[derive(Debug, Clone)]
pub struct Prepared {
    /// 归一化后的文本（展示与比较都用它）
    pub normalized: String,
    /// 归一化文本的字符数（提前算好，避免每次 `chars().count()`）
    pub char_len: usize,
    /// 字符 → 出现次数
    freq: HashMap<char, u32>,
    /// 2-gram → 出现次数
    grams: HashMap<u32, u32>,
    /// 2-gram 自点积 `Σ count²`（余弦分母的一半，预计算）
    gram_self_dot: u64,
    /// 拼音 token → 出现次数。`None` = 这一侧没开拼音级（不构建 = 零开销，
    /// 同时是 `matches` 的安全护栏：**两侧表都在**才比较）。
    pinyin_freq: Option<HashMap<u32, u32>>,
    /// 拼音 token 数（长度快筛与阈值折算都用它，不能从频次表长度推）
    pinyin_len: usize,
}

impl Prepared {
    /// 解析一条弹幕的文本（归一化 + 全部预计算）。
    ///
    /// `use_pinyin` 打开时才构建拼音表（每个汉字一次音节查表）。调用方必须对
    /// 所有 `Prepared` 传同一个值——两侧不一致时拼音级会被跳过，而**不会**
    /// 把"空表 vs 空表 = 距离 0"误判成相同。
    pub fn new(text: &str, use_pinyin: bool) -> Self {
        let normalized = normalize(text);
        let freq = char_freq(&normalized);
        let grams = gram_freq(&normalized);
        let gram_self_dot = grams.values().map(|v| (*v as u64) * (*v as u64)).sum();
        let pinyin_freq = use_pinyin.then(|| {
            let mut m: HashMap<u32, u32> = HashMap::new();
            for t in pinyin_tokens(&normalized) {
                *m.entry(t).or_insert(0) += 1;
            }
            m
        });
        let pinyin_len = pinyin_freq
            .as_ref()
            .map(|m| m.values().map(|v| *v as usize).sum())
            .unwrap_or(0);
        Self {
            char_len: normalized.chars().count(),
            normalized,
            freq,
            grams,
            gram_self_dot,
            pinyin_freq,
            pinyin_len,
        }
    }

    /// 取 2-gram 表（[`gram_cosine`] 用）。
    pub fn grams(&self) -> &HashMap<u32, u32> {
        &self.grams
    }

    /// 拼音 token 数（0 = 这一侧没构建拼音表）。
    pub fn pinyin_len(&self) -> usize {
        self.pinyin_len
    }
}

/// 拼音音节 token 的起始偏移：**必须大于最大 char 码位**（0x10FFFF），
/// 这样"音节 token"与"非汉字字符 token"（直接用码位）互不碰撞。
const PINYIN_TOKEN_BASE: u32 = 0x20_0000;

/// 一条文本的拼音 token 序列（PiliNara `pinyin_encoder.dart` 的等价实现）。
///
/// 规则：
/// - **汉字** → 一个 token（**最常用读音**；音节先经 [`syllable_id`] 归一成
///   进程内 id）；
/// - **非汉字**（字母/数字/标点/emoji）与词典里查不到的罕见字 → 直接用码位
///   当 token（对齐 pakku `encode()` 里"非词典字符原样保留"的分支；差别只在
///   pakku 额外把 ASCII 大写折成小写，而这里吃的是**归一化后**的文本，
///   `normalize` 已经做过全角折叠）。
///
/// **多音字不展开**（与 pakku 的 primary + secondary 有一处差异，如实声明）：
/// `pinyin` crate 的 `to_pinyin_multi()` 会给出一串读音，实测"耗子尾汁"4 个字
/// 会炸成 10 个 token（"耗"就带好几个罕见读音），罕见读音反而把两个同音短语
/// 的音节表推远——bag distance 从此不再是"读音有多近"的度量。所以这里只取
/// `to_pinyin()` 的最常用读音，与 pakku 的 **primary** 一致，代价是不认得
/// "蚌"读 bèng 这类次常用读音（那一侧的谐音要靠宽松的阈值兜住）。
///
/// 与 pakku 的另一处差异：pakku 的词典只有 33 个**声母分组** id（id=52 覆盖
/// 302 个 sh/ch 系汉字），本模块用**完整无声调音节**——更细，因此"同音不同字"
/// 照旧合并，而"同声母不同音"不再被判成相同。
///
/// **声调被丢弃**：`plain()` 不带声调，于是"是/shì"与"时/shí"同为 `shi`
/// （pakku 同样忽略声调），"这话说的对"与"这话说得对"因此完全同型。
fn pinyin_tokens(text: &str) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::with_capacity(text.chars().count());
    for ch in text.chars() {
        match ch.to_pinyin() {
            Some(pinyin) => out.push(PINYIN_TOKEN_BASE + syllable_id(pinyin.plain())),
            None => out.push(ch as u32),
        }
    }
    out
}

/// 音节 → 进程内稳定 id（bag distance 只要求"同一音节同一 id"）。
///
/// 用全局映射而不是字符串 key：音节表只有几百项，但每条弹幕都要查十几次，
/// 字符串哈希 + 比较在几千条的规模上不值当。锁只在构建拼音表时被摸到
/// （每个汉字一次），与合并的整体开销相比可以忽略。
fn syllable_id(syllable: &str) -> u32 {
    static IDS: OnceLock<Mutex<HashMap<String, u32>>> = OnceLock::new();
    let ids = IDS.get_or_init(|| Mutex::new(HashMap::new()));
    // 中毒锁也要能用：这里没有跨临界区的共享不变量（最坏只是丢掉一个 id）
    let mut ids = ids.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(id) = ids.get(syllable) {
        return *id;
    }
    let id = ids.len() as u32;
    ids.insert(syllable.to_string(), id);
    id
}

/// 字符频次表。
fn char_freq(s: &str) -> HashMap<char, u32> {
    let mut m: HashMap<char, u32> = HashMap::new();
    for c in s.chars() {
        *m.entry(c).or_insert(0) += 1;
    }
    m
}

/// 字符距离 = 两侧频次表的**差值之和**（O(n)，非编辑距离 DP）。
///
/// 语义：把 a 变成 b 需要增删多少个字符（忽略顺序）。与编辑距离的差别是
/// "换序"不计代价（"AB"vs"BA" 距离 0），对弹幕场景这是**优点**——换序往往
/// 是同一句话不同人打字的习惯差异。
///
/// 实现是**两趟**遍历两张表，与上游 `similarity_matcher.dart:126-137` 的
/// `_bagDistance` 同构：第一趟遍历 a 的每个 key，累加 `|a[k] - b[k]|`
/// （`b[k]` 缺失记 0，`abs_diff` 直接给出绝对值、不需要 max/min）；第二趟补上
/// **只在 b 里出现**的 key 的计数。合计就是并集上的 `Σ|a-b|`——不必真的构造
/// 并集，也没有 max+min-min 之类的化简技巧（就是两趟，各一遍）。
///
/// （这里修过一个移植缺陷：旧实现第一趟写成 `if b[k] < a[k] { += a[k] - b[k] }`，
/// 于是 `b[k] > a[k]` 的方向被整个漏掉——`char_distance("哈哈哈哈","哈哈哈哈哈")`
/// 会返回 0（上游 1），且交换两边得到的值不同（1 vs 6 那对反例见单测
/// `char_distance_is_symmetric_and_counts_both_directions`）。距离偏小 ⇒ 比上游
/// 更容易合并，属于实打实的降级，务必保持 `abs_diff`。）
pub fn char_distance(a: &Prepared, b: &Prepared) -> u32 {
    bag_distance(&a.freq, &b.freq)
}

/// 两张频次表的 bag distance（并集上的 `Σ|a-b|`），字符级与拼音级共用。
///
/// 对称（`d(a,b) == d(b,a)`）：第一趟覆盖 a 的每个 key（含只有 a 有的），第二趟
/// 覆盖只有 b 有的 key——两边合起来恰好是并集，一个 key 都不会漏。
fn bag_distance<K: Hash + Eq>(a: &HashMap<K, u32>, b: &HashMap<K, u32>) -> u32 {
    let mut dist: u32 = 0;
    for (k, x) in a {
        let y = b.get(k).copied().unwrap_or(0);
        dist += x.abs_diff(y);
    }
    for (k, y) in b {
        if !a.contains_key(k) {
            dist += *y;
        }
    }
    dist
}

/// 2-gram 哈希乘数（PiliNara `similarity_matcher.dart:10`）。
const GRAM_HASH_MOD: u32 = 1007;

/// 2-gram 频次表：`gram = (prev % 1007) * 1007 + (cur % 1007)`，**首尾环绕**。
///
/// 两个细节都不能省：
/// - **两个字符各自先取模**：unicode 码点可达 0x10FFFF，直接 `prev * 1007`
///   会远超 u16 语义的原版取值范围（原版 Dart 里 `prev` 已被取模，乘完
///   < 1007² ≈ 1.0e6）；取模后 gram 落在 `[0, 1014049)`，碰撞面小且与
///   PiliNara 的哈希分布一致。
/// - **首尾环绕**：起点取**最后一个字符**，于是首字符与末字符也组成一个
///   gram。作用见 [`gram_cosine`] 的说明。
///
/// gram 数 = 字符数（单字符也产生 1 个 gram），因此不会出现空向量。
pub fn gram_freq(s: &str) -> HashMap<u32, u32> {
    let mut m: HashMap<u32, u32> = HashMap::new();
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return m;
    }
    let mut prev = chars[chars.len() - 1] as u32 % GRAM_HASH_MOD;
    for cur in chars {
        let cur = cur as u32 % GRAM_HASH_MOD;
        let gram = prev * GRAM_HASH_MOD + cur;
        *m.entry(gram).or_insert(0) += 1;
        prev = cur;
    }
    m
}

/// 2-gram 余弦相似度，返回**整数百分**（0..=100）。
///
/// 公式 `floor(100 * x² / (y · z))`（PiliNara `similarity_matcher.dart:139-169`），
/// 其中 `x` = 点积、`y`/`z` = 各自的 gram 自点积（`Σ count²`）。
/// 用 `x*x / (y*z)` 而不是 `x/√y · x/√z` 的整数开方形式：后者要在 `f64`
/// 与整数间反复转换，表达也绕，而这里只用于与阈值比较。
///
/// `y == 0 || z == 0 || x == 0` → 返回 0（无公共 gram = 不相似；也避免除零）。
pub fn gram_cosine(a: &Prepared, b: &Prepared) -> i32 {
    if a.gram_self_dot == 0 || b.gram_self_dot == 0 {
        return 0;
    }
    let (small, large) = if a.grams.len() <= b.grams.len() {
        (&a.grams, &b.grams)
    } else {
        (&b.grams, &a.grams)
    };
    let x: u64 = small
        .iter()
        .filter_map(|(g, u)| large.get(g).map(|v| (*u as u64) * (*v as u64)))
        .sum();
    if x == 0 {
        return 0;
    }
    // 先乘后除，且用 u128 排除溢出（x 上限 ≈ 字符数²，长句也只有 ~1e4²）
    let score = 100u128 * (x as u128) * (x as u128)
        / ((a.gram_self_dot as u128) * (b.gram_self_dot as u128));
    score.min(100) as i32
}

/// 匹配级别（哪一级判定命中）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matches {
    /// 归一化文本完全相同
    Exact,
    /// 字符频次距离在阈值内
    Distance,
    /// 拼音（音节序列）频次距离在阈值内——谐音弹幕，见 [`pinyin_tokens`]
    Pinyin,
    /// 2-gram 余弦在阈值内
    Cosine,
    /// 不相似
    No,
}

impl MergeParams {
    /// 该长度组合下**允许的最大字符距离**（超过它即不相似）。
    ///
    /// 直接照搬 PiliNara `similarity_matcher.dart:119-124` 的两个分支：
    /// ```text
    /// min_danmaku_size = max(1, 2 * max_distance)
    /// len_sum >= min_danmaku_size → distance <= max_distance
    /// len_sum <  min_danmaku_size → distance <  max_distance * len_sum / min_danmaku_size
    /// ```
    /// 注意第二分支是 **Dart 的 `double` 除法 + 严格小于**（不是整数除法）：
    /// 想"等价地"改成整数运算必须交叉相乘 `distance * min_size < max_distance * len_sum`。
    /// 本函数返回**上确界**（满足该严格不等式的最大整数），于是调用方仍可
    /// 用 `<=` 一次判完两个分支：
    /// `floor((max_distance * len_sum - 1) / min_size)`。
    ///
    /// 推论（值得知道，不是 bug）：默认参数下短句几乎无法靠距离级合并——
    /// `max_distance=5` 时 `min_size=10`，"对"+"对呀"（len_sum=3）上确界是 1，
    /// 而"对"+"好"（len_sum=2）是 0。要合并更短的句对就得把 `max_distance`
    /// 调大（PiliNara 设置页的 0/3/5/8 预设正是这个用途）。
    pub fn max_distance_for(&self, len_a: usize, len_b: usize) -> i32 {
        let min_size = (2 * self.max_distance).max(1) as usize;
        let len_sum = len_a + len_b;
        if len_sum >= min_size {
            return self.max_distance;
        }
        let scaled = self.max_distance as i64 * len_sum as i64;
        if scaled <= 1 {
            return 0;
        }
        ((scaled - 1) / min_size as i64).max(0) as i32
    }

    /// 完整五级判定（命中即返回，不再算后面的级别）。
    ///
    /// 顺序（PiliNara `similarity_matcher.dart:16-80`，逐级对齐）：
    /// 1. 归一化文本完全相同 → [`Matches::Exact`]；
    /// 2. **长度门** `|Δlen| <= 折算阈值` 才去算字符频次距离 → [`Matches::Distance`]；
    /// 3. **拼音级**（`use_pinyin`，默认开、PiliNara `storage_pref.dart:758-759`
    ///    默认 true）：拼音长度快筛 → 音节 bag distance → [`Matches::Pinyin`]；
    /// 4. **无公共字符守卫**：字符距离**已算出**且 `>= len_sum` 时跳过余弦级；
    /// 5. 2-gram 余弦 `>= max_cosine` → [`Matches::Cosine`]。
    ///
    /// ⚠️ 长度门**只包住第 2 级**，不是整条判定的前置否（上游
    /// `similarity_matcher.dart:33-44` 的 `if (|Δlen| <= maxDistance)` 只包住
    /// `charDist` 的计算；门没过时 `charDist` 保持 null）。所以 `|Δlen| > 阈值`
    /// **不等于**判不相似：第 3/4/5 级照常执行，余弦仍可能接住。第 4 级的守卫
    /// 同理只在 `charDist` 有值时为真（上游同款写法
    /// `noCommonChar = charDist != null && charDist >= lenSum`）。
    ///
    /// 拼音级插在**字符距离之后、余弦之前**不是随手放的：PiliNara 的顺序就是
    /// 这样（`similarity_matcher.dart:46-62`），pakku.js 亦然（距离级便宜、
    /// 余弦级贵，拼音级居中且能抓住"谐音刷屏"——"这也太草了"与"这也太艹了"）。
    ///
    /// 三处阈值语义必须照抄，否则边界行为会变：
    /// - 距离级 `distance <= 阈值`（[`Self::max_distance_for`] 已把短句的
    ///   严格小于折算成上确界）；
    /// - 拼音级用**同一套**长度折算，但长度取**拼音 token 数**而不是字符数
    ///   （多音字会占多个 token，与 PiliNara 的 `pinyinLength` 同义）；
    /// - 余弦级 **`score >= max_cosine` 命中**（闭区间，默认 45 即"余弦
    ///   相似度 ≥45%"算相似）。`max_cosine > 100` 视为关闭该级。
    pub fn matches(&self, a: &Prepared, b: &Prepared) -> Matches {
        if a.normalized == b.normalized {
            return Matches::Exact;
        }
        let (la, lb) = (a.char_len, b.char_len);
        let threshold = self.max_distance_for(la, lb);
        // 长度门**只跳过字符距离这一级**：`|Δlen| > 阈值` ⇒ 距离级必然超标
        // （bag distance ≥ 两侧长度之差），这次比对可以省；但拼音级与余弦级
        // 照常执行（上游 `similarity_matcher.dart:33-44` 同样只把 charDist 的
        // 计算包在门里，门没过时 charDist 保持 null）。
        let mut char_dist: Option<u32> = None;
        if (la as i64 - lb as i64).unsigned_abs() <= threshold as u64 {
            let dist = char_distance(a, b);
            char_dist = Some(dist);
            if dist <= threshold as u32 {
                return Matches::Distance;
            }
        }
        // 拼音级：两侧都得构建过拼音表才比较（`Prepared::new(text, false)` 的
        // 一侧表为 None → 跳过，而不是"空表距离 0"式的误判）
        if self.use_pinyin
            && let (Some(pa), Some(pb)) = (&a.pinyin_freq, &b.pinyin_freq)
            && (a.pinyin_len as i64 - b.pinyin_len as i64).unsigned_abs()
                <= self.max_distance as u64
        {
            let pinyin_dist = bag_distance(pa, pb);
            if pinyin_dist <= self.max_distance_for(a.pinyin_len, b.pinyin_len) as u32 {
                return Matches::Pinyin;
            }
        }
        // 无公共字符守卫：复用已算出的 charDist。距离 ≥ 两侧长度之和意味着
        // 没有任何一个字符是双方共有的（每个字符都只出现在一侧），此时候选
        // 之间必无公共 2-gram，余弦恒为 0，不必再算——与上游一致，**只在字符
        // 距离已经算出时**生效（`similarity_matcher.dart:64-77` 的
        // `noCommonChar = charDist != null && charDist >= lenSum`；长度门没过时
        // charDist 为 null、上游照样算余弦，结果恒为 0，只有 `max_cosine <= 0`
        // 这种退化配置才会因此命中）。
        if let Some(dist) = char_dist
            && dist >= (la + lb) as u32
        {
            return Matches::No;
        }
        if self.max_cosine <= 100 {
            let score = gram_cosine(a, b);
            if score >= self.max_cosine {
                return Matches::Cosine;
            }
        }
        Matches::No
    }

    /// 该条目是否**允许参与合并**。
    ///
    /// 跳过清单（PiliNara `clusterer.dart:192-209`）：
    /// - `mode == 7` 高级弹幕、`mode == 8/9` 代码/BAS 弹幕：它们是脚本或
    ///   定位弹幕，合并会破坏其语义；
    /// - `pool == 1` 字幕弹幕：字幕由字幕轨独立渲染，合并是错的；
    /// - `mode == 4` 底部弹幕：常是"字幕组"之类的固定声明，堆叠合并无意义。
    ///
    /// 注意是**按开关逐条跳过**：`skip_advanced` / `skip_subtitle` /
    /// `skip_bottom` 默认值为 true/true/false（与 PiliNara 默认一致），
    /// 关掉开关即允许它们参与。
    pub fn is_mergeable(&self, d: &Danmaku) -> bool {
        if self.skip_advanced && d.mode == 7 {
            return false;
        }
        if d.mode == 8 || d.mode == 9 {
            return false;
        }
        if self.skip_subtitle && d.pool == 1 {
            return false;
        }
        if self.skip_bottom && d.mode == 4 {
            return false;
        }
        true
    }

    /// 分桶键：`cross_mode=false` 时按 mode 分桶（滚动不与非滚动合并）。
    fn bucket_of(&self, d: &Danmaku) -> i32 {
        if self.cross_mode { 0 } else { d.mode }
    }

    /// 合并后的字号：`ceil(15 × 倍率)`，**门槛内取基准**。
    ///
    /// 逐条对齐 PiliNara `pages/danmaku/controller.dart:339-347`（它拿这个值当
    /// 元素字号用）与 pakku `post_combine.ts:239`（`Math.ceil(rep_dm.fontsize *
    /// enlarge_rate)` 的落地；倍率公式本身在 `post_combine.ts:13-15`）：
    /// ```text
    /// rate = enlarge && count > enlargeThreshold ? ln(count)/ln(logBase) : 1.0
    /// pakku : fontsize = ceil(源字号 × rate)     ← 宿主层，见 merged_to_item
    /// 本模块: fontsize = ceil(15 × rate)         ← 以 BASE_FONTSIZE 为基准
    /// ```
    /// 三个要点（第一条是本模块修过的移植缺陷，务必保持）：
    /// - **门槛是严格大于**（pakku 默认 5、PiliNara 默认 7）：门槛内 rate 恒为
    ///   1.0。少了这个门槛，count=2 会得到 `ln2/ln5 = 0.43` 的倍率——比没合并的
    ///   还小一大截；
    /// - `enlarge=false` 或 `log_base <= 1` → 倍率 1.0；
    /// - 与 pakku 的**一处有意差异**：pakku 的 rate 恒为 `ln(count)/ln(5)`，
    ///   count>5 时必然 >1；本模块额外把倍率截断在 1.0，这样即便用户把
    ///   `log_base` 调到 10（pakku/PiliNara 设置页的上限）也不会出现
    ///   "放大开关把弹幕变小"——"放大"只该放大。
    ///
    /// 默认（门槛 5、底 5）曲线：6 条 1.11×、10 条 1.43×、20 条 1.86×、
    /// 50 条 2.43×、100 条 2.86×（与 `pakku-port-spec.md` §1.10 的表一致）。
    pub fn fontsize_for(&self, count: u32) -> f64 {
        (BASE_FONTSIZE * self.enlarge_rate(count)).ceil()
    }

    /// 字号放大倍率（pakku `calc_enlarge_rate`）。
    ///
    /// 这是**宿主要用的那个值**：pakku 在整条弹幕的最终字号上取 `ceil`，
    /// 所以 `ceil(源字号 × 倍率)` 才是它的曲线（见 `Merged::enlarge_rate`）。
    pub fn enlarge_rate(&self, count: u32) -> f64 {
        if !self.enlarge || count <= self.enlarge_threshold || self.enlarge_log_base <= 1.0 {
            return 1.0;
        }
        ((count as f64).ln() / self.enlarge_log_base.ln()).max(1.0)
    }
}

// ===================== 三、时间窗聚类 =====================

/// 合并一个**已按时间升序排列**的弹幕序列。
///
/// 输入必须升序（调用方按 `progress_ms` 排好）——本函数用单遍扫描 + 活动簇
/// 队列，不做任何排序，也不做"乱序也能正确"的兜底（那会掩盖调用方的 bug）。
/// 输出同样按时间升序。
///
/// 升序还是**淘汰优化**的前提：簇首时间随输入非递减 ⇒ 过窗的簇必是队首连续的
/// 一段（见 [`flush_expired`]），桶内下标因此只需整体前移。
///
/// 输出里：[`Merged::count`] 为 1 的条目是**原样透传**的单条（未参与合并的
/// 条目也必须出现在输出里，否则调用方会丢弹幕）。
pub fn merge(items: &[Danmaku], params: &MergeParams) -> Vec<Merged> {
    let mut buckets: HashMap<i32, Bucket> = HashMap::new();
    let mut out: Vec<Merged> = Vec::new();

    for (i, d) in items.iter().enumerate() {
        if !params.is_mergeable(d) {
            out.push(single(d, params));
            continue;
        }
        let prepared = Prepared::new(&d.content, params.use_pinyin);
        // 空文本（全是标点/空白）不参与合并：它们之间距离恒为 0，会把
        // 一堆无关的空弹幕并成一条
        if prepared.normalized.is_empty() {
            out.push(single(d, params));
            continue;
        }
        let key = params.bucket_of(d);
        let bucket = buckets.entry(key).or_default();
        // 先淘汰过窗的簇（升序遍历 ⇒ 被淘汰的簇之后不会再涨）
        flush_expired(bucket, d.progress_ms, params, &mut out, items);

        // 两段判定（上游 `clusterer.dart:115-134` 同构）：
        // ① 先查**精确相同**的簇（`exactMatchMap`），命中就直接并入；
        // ② 没命中才顺序扫描活动簇、**只与簇首 root 比**，第一个命中即并入
        //    （不取最优分，也不与 peers 互比）。
        // 说明：升序输入契约下 ① 是**纯快路径**——省的是比较次数，不是判定结果
        // （精确簇的 root 必然也命中同文本候选，且新簇一律追加在队尾，顺序扫描
        // 本来也会选中它）。它让"第 N 条完全相同的弹幕"以一次查表取代
        // O(活动簇数) 次相似度计算；核对说明见单测
        // `exact_same_text_prefers_the_cluster_that_already_has_it`。
        if let Some(k) = bucket.exact_cluster(&prepared.normalized) {
            bucket.clusters[k].push(i);
            continue;
        }
        let mut target: Option<usize> = None;
        for (k, c) in bucket.clusters.iter().enumerate() {
            if params.matches(&c.root, &prepared) != Matches::No {
                target = Some(k);
                break;
            }
        }
        match target {
            Some(k) => {
                bucket.clusters[k].push(i);
                // 新成员把自己那条精确键挂到它并入的簇上（上游 `clusterer.dart:130`）
                bucket.register(&prepared.normalized, k);
            }
            None => {
                let idx = bucket.clusters.len();
                bucket.register(&prepared.normalized, idx);
                bucket.clusters.push(Cluster::new(i, d.progress_ms, prepared));
            }
        }
    }

    // 收尾：把仍活动的簇全部产出（同样按时间升序，簇内首个时间即为序）
    let mut rest: Vec<Cluster> = buckets.into_values().flat_map(|b| b.clusters).collect();
    rest.sort_by_key(|c| c.first_progress);
    for c in &rest {
        out.push(c.finish(items, params));
    }
    // 合并结果与透传条目混在一起，最后整体按时间排序
    out.sort_by_key(|m| m.item.progress_ms);
    out
}

/// 单个条目 → 透传结果（count=1，倍率 1.0，不带标记）。
fn single(d: &Danmaku, params: &MergeParams) -> Merged {
    Merged {
        item: d.clone(),
        count: 1,
        enlarge_rate: 1.0,
        fontsize: params.fontsize_for(1),
        show_count: false,
    }
}

/// 十进制数字 → 下标数字串（`123` → `₁₂₃`）。
///
/// 码位 = `U+2080 + digit`（pakku `post_combine.ts:46-53` 的
/// `SUBSCRIPT_CHARS`，逐位映射，不做负数/前导零处理）。
pub fn to_subscript(mut value: u32) -> String {
    if value == 0 {
        return "₀".to_string();
    }
    let mut digits: Vec<char> = Vec::new();
    while value > 0 {
        digits.push(char::from_u32(0x2080 + value % 10).unwrap_or('0'));
        value /= 10;
    }
    digits.reverse();
    digits.into_iter().collect()
}

/// 给合并后的文本加条数标记（pakku `make_mark_meta`，`post_combine.ts:55-72`；
/// 构造在 `post_combine.ts:153`，调用在 `build_text` 的 `post_combine.ts:113` /
/// `117`——注意 246 那一处不是标记调用点，它是"合并弹幕去掉动画特效"的分支）。
///
/// - `count <= mark_threshold` → **文本原样返回**（默认门槛 1，所以合并 2 条就标）；
/// - 默认形式 `₍₅₎文本`（下标数字 + **前缀**）：`DANMU_SUBSCRIPT=true`、
///   `DANMU_MARK='prefix'`；后置是 `文本₍₅₎`，非下标是 `[x5]`；
/// - `mark_position = Off` → 原样返回（条数统计照常，只是不写进文本）。
///
/// 这个函数放在引擎里而不是宿主里：标记形式是**用户可见契约的一部分**
/// （`pakku-port-spec.md` §"落点建议"），放这里才能被单测钉住。
pub fn apply_count_mark(text: &str, count: u32, params: &MergeParams) -> String {
    if count <= params.mark_threshold || params.mark_position == CountMarkPosition::Off {
        return text.to_string();
    }
    let mark = match params.mark_style {
        CountMarkStyle::Subscript => format!("₍{}₎", to_subscript(count)),
        CountMarkStyle::Bracketed => format!("[x{count}]"),
    };
    match params.mark_position {
        CountMarkPosition::Prefix => format!("{mark}{text}"),
        CountMarkPosition::Suffix => format!("{text}{mark}"),
        CountMarkPosition::Off => text.to_string(),
    }
}

/// 活动簇。
#[derive(Debug)]
struct Cluster {
    /// 簇首出现时间（淘汰判定与相似度基准都用它）
    first_progress: i64,
    /// 簇内全部条目在**输入切片 `items` 里的下标**，不是条目本身。
    ///
    /// **为什么存下标而不存 `Danmaku`**：合并是"读一遍输入、就地产出结果"的
    /// 单遍扫描，输入 `items` 在整个 `merge` 期间由调用方持有、生命周期更长。
    /// 存条目就意味着**每条输入都被深拷贝一次**（`Danmaku` 带 3 个 `String`，
    /// 单条约 180-200B）——热门视频 10 万条 ≈20MB 纯瞬态分配，而且这份峰值
    /// 叠在"新旧两份 timeline 都在内存里"之上。存下标后簇只占 8B/条，
    /// 代表条目在 [`Cluster::finish`] 里才从 `items` 克隆**一次**（输出本来
    /// 就要拥有一份，见 `Merged::item`）。
    members: Vec<usize>,
    /// 相似度基准 = **簇首条目的归一化文本**，全程不换。
    ///
    /// PiliNara 把新成员与 `cluster.root`（不是与 peers）比较、且 root 在
    /// 生命周期内不变（`clusterer.dart:127`）。这一点必须保持：若让基准随
    /// "当前最高频文本"滚动更新，簇边界会漂移——前 10 条与簇首相似、第 11 条
    /// 起却都与新基准不相似，同一个刷屏被切成好几簇。
    root: Prepared,
}

impl Cluster {
    fn new(first_idx: usize, first_progress: i64, prepared: Prepared) -> Self {
        Self {
            first_progress,
            members: vec![first_idx],
            root: prepared,
        }
    }

    fn push(&mut self, idx: usize) {
        self.members.push(idx);
    }

    /// 产出代表弹幕（PiliNara `clusterer.dart:219-226` 的 `_buildRepresentative`
    /// + `clusterer.dart:228-233` 的 `_pickRepresentativePeer` + `clusterer.dart:235-256`
    /// 的 `_chooseText`，三段逐条对齐）。
    ///
    /// - `count` = 簇内条目数（上游 `peers.length`）；
    /// - 时间取**簇内 `percent%` 位**（`floor(n * percent / 100)`，并 clamp 到
    ///   `[0, n-1]`）——不取簇首是为了避免"合并后的弹幕比原弹幕提前好几秒出现"；
    /// - 文本：**单遍 running-max 累加器**，与上游 `_chooseText` 同构——按
    ///   **归一化文本**计数，计数**严格大于**当前最高值时**重置**候选列表、
    ///   **相等**时**追加**，最后在候选里按**原始长度升序**取上中位
    ///   （`len ~/ 2`）。候选里是"最后一次把计数推高到 bestCount 的那些条目"，
    ///   而不是该归一化文本的全部出现：于是多个写法计数**并列**时留下的是
    ///   **后到者**，不是字典序最小者。上游唯一未定义的点是 Dart 的
    ///   `List.sort` 不稳定（等长并列的先后没有保证），本模块改用稳定排序
    ///   （保持条目出现次序）以求可复现；
    /// - **模式提升**（[`MergeParams::mode_elevation`]，pakku `post_combine.ts:219-222`
    ///   的 `max_mode` 计算 + `post_combine.ts:229-230` 的 `MODE_ELEVATION` 落地）：
    ///   簇内含底部（4）⇒ 代表变底部；否则含顶部（5）⇒ 变顶部。底部优先；
    /// - 其余字段（颜色/字号/pool）取**代表位置那条**的；
    /// - **发送者元数据**（`user_id` / `user_name` / `user_level`）同样取
    ///   **代表位置那条自己的**，不跨条目混合、不按频次统计：它们是"这条弹幕
    ///   属于谁"的身份信息（宿主拿它们填 Erika 的 `DanmakuItem`，内核据此跑
    ///   用户级屏蔽规则）。
    ///
    ///   与文本那一步的取舍不同：代表条目的 `content` 会被换成**簇内另一条**
    ///   的原始文本（running-max 选出的写法），而身份信息**不跟着换**。理由是
    ///   错配的后果不对称——文本换写法只关乎观感，而"甲的用户名/hash 配乙的
    ///   文本"会让用户屏蔽某个人时屏蔽到别人；代表条目的身份至少与"这条弹幕
    ///   在何时、以何 mode 出现"同源。簇内其余条目的身份就此丢弃（合并是
    ///   多条聚成一条，这是必然的信息损失），因此**同一窗口内不同用户的重复
    ///   刷屏合并后只保留代表那一份身份**，这是刻意的行为而不是漏填。
    fn finish(&self, items: &[Danmaku], params: &MergeParams) -> Merged {
        let count = self.members.len() as u32;
        let n = self.members.len();
        let idx = ((n as u64 * params.representative_percent as u64) / 100)
            .min(n.saturating_sub(1) as u64) as usize;
        // 代表条目：整个 `merge` 里**唯一一次**按值克隆成员（输出 `Merged::item`
        // 本来就得拥有一份，见 `Cluster::members` 的字段注释）。
        let mut item = items[self.members[idx]].clone();

        // 文本选择：单遍 running-max 累加器（上游 `clusterer.dart:235-256` 的
        // `_chooseText`）——严格更大才重置候选、相等则追加
        let mut norm_counts: HashMap<String, u32> = HashMap::new();
        let mut best_count: u32 = 0;
        let mut best_texts: Vec<&str> = Vec::new();
        for &mi in &self.members {
            let m = &items[mi];
            let count = norm_counts.entry(normalize(&m.content)).or_insert(0);
            *count += 1;
            if *count > best_count {
                best_count = *count;
                best_texts.clear();
                best_texts.push(m.content.as_str());
            } else if *count == best_count {
                best_texts.push(m.content.as_str());
            }
        }
        // 候选按**原始长度升序**取上中位；候选必然非空（第一条一定触发重置）
        best_texts.sort_by_key(|s| s.chars().count());
        if let Some(text) = best_texts.get(best_texts.len() / 2) {
            // 用**原始文本**展示：归一化结果只用于比较，显示它会让用户
            // 看到一条"被改过的弹幕"
            item.content = (*text).to_string();
        }
        // 模式提升：底部(4) > 顶部(5) > 其他（不降级，只提升）
        if params.mode_elevation {
            if self.members.iter().any(|&mi| items[mi].mode == 4) {
                item.mode = 4;
            } else if self.members.iter().any(|&mi| items[mi].mode == 5) {
                item.mode = 5;
            }
        }
        Merged {
            item,
            count,
            enlarge_rate: params.enlarge_rate(count),
            fontsize: params.fontsize_for(count),
            show_count: count > params.mark_threshold,
        }
    }
}

/// 一个模式桶（`cross_mode=false` 时每个 mode 一个）：活动簇 + 精确文本索引。
///
/// `exact` 的键与上游 `clusterer.dart:76-77` 的 `getExactKey` 是**同一套键空间**：
/// 非跨模式时上游用 `'${mode}:${normalizedText}'`，本模块按 mode 分桶、键里只留
/// 归一化文本（mode 由桶本身承担）；跨模式时上游退化成裸 `normalizedText`，
/// 本模块这时所有条目同属 bucket 0——两边等价。
#[derive(Default)]
struct Bucket {
    /// 活动簇，按簇首时间升序（升序输入 ⇒ 追加即有序）
    clusters: Vec<Cluster>,
    /// **已淘汰的簇数**。`exact` 里存的是**绝对下标** = `base` + 在 `clusters`
    /// 里的下标，于是淘汰队首的簇时不必给任何一个键重编号：簇一被摘掉，`base`
    /// 前移，落在 `base` 之前的旧下标自然失效。
    base: usize,
    /// 归一化文本 → 该文本所属簇的绝对下标（上游 `exactMatchMap`）
    exact: HashMap<String, usize>,
}

impl Bucket {
    /// 精确相同文本所在的簇（在 `clusters` 里的下标），没命中返回 None。
    ///
    /// 不变式：`exact[k] = abs` 且 `abs >= base` 时，`clusters[abs - base]` 就是
    /// 当初把 `k` 挂上去的那个簇、且它仍然活动——因为新簇一律追加在队尾
    /// （绝对下标单调递增），淘汰又只从队首成段摘除（`base` 与剩余下标同步前移），
    /// 所以绝对下标与簇的对应关系在整个 `merge` 里是稳定的。
    fn exact_cluster(&self, normalized: &str) -> Option<usize> {
        let abs = *self.exact.get(normalized)?;
        (abs >= self.base && abs - self.base < self.clusters.len()).then(|| abs - self.base)
    }

    /// 把某个簇登记到这条归一化文本下（上游 `clusterer.dart:130` / `138`）。
    fn register(&mut self, normalized: &str, live_idx: usize) {
        self.exact.insert(normalized.to_string(), self.base + live_idx);
    }
}

/// 淘汰过窗的簇：簇首时间与当前条目时间差 **> 窗口** 即输出。
///
/// 严格大于（不是大于等于）：同一毫秒边界的弹幕应当有机会合并——用 `>=`
/// 会让恰好落在窗口边界的重复弹幕永远各自成簇。
///
/// 只淘汰**队首连续的一段**：簇首时间随输入升序非递减（[`merge`] 的输入契约），
/// 过窗的簇必在最前面连续排着，因此不需要扫全表、也不需要给桶内下标重编号
/// （见 [`Bucket::exact_cluster`]）。
fn flush_expired(
    bucket: &mut Bucket,
    now_ms: i64,
    params: &MergeParams,
    out: &mut Vec<Merged>,
    items: &[Danmaku],
) {
    let expired = bucket
        .clusters
        .iter()
        .take_while(|c| now_ms - c.first_progress > params.window_ms)
        .count();
    if expired == 0 {
        return;
    }
    bucket.base += expired;
    for c in bucket.clusters.drain(..expired) {
        out.push(c.finish(items, params));
    }
}

// ===================== 四、高能进度条（本地弹幕密度曲线） =====================

/// 高能曲线参数（默认值照搬 PiliNara `danmaku_density_trend.dart:10-20`）。
#[derive(Debug, Clone, PartialEq)]
pub struct TrendParams {
    /// 采样点目标数
    pub samples: usize,
    /// 采样点最小步长（毫秒）
    pub min_step_ms: i64,
    /// 高斯窗基准（毫秒）
    pub base_window_ms: f64,
}

impl Default for TrendParams {
    fn default() -> Self {
        Self {
            samples: 400,
            min_step_ms: 1000,
            base_window_ms: 8000.0,
        }
    }
}

/// 本地计算高能曲线（**服务端 `pbp` 数据缺失时仍可用**）。
///
/// 算法（**本地重写**，对照 PiliNara `DanmakuDensityTrend` 的 `build` /
/// `_calculateDynamicWindow` / `_buildGaussian` / `_smoothGaussian` / `_dispval`
/// ——按符号名引用，不写行号以免漂移）：
/// 1. 采样点 `n = min(samples, duration_ms / min_step_ms)`，步长 `duration/n`；
/// 2. 每个采样点用**高斯核**累加附近弹幕的权重，`sigma = window/3`，
///    截断在 ±3σ；
/// 3. 窗宽随**局部密度**自适应：`window = 8000 / sqrt(max(1, density/10))`，
///    先 clamp 到 [2000, 20000]，再 clamp 到 `duration * 0.12`；
/// 4. 单条权重 = `sqrt(字符数) * (fontsize/25 clamp 0.7..2.5) ^ 1.5`；
/// 5. 归一化到 0..1 后做 `pow(v, 0.8)`（抬升低值，观感更连续）；
/// 6. 卷积平滑 `[0.25, 0.5, 0.25]`：密度 >50/min 两轮、>20/min 一轮；
/// 7. 排除 mode 8/9（代码/BAS 弹幕，出现密度与内容热度无关）。
///
/// **与上游的三处差异（如实声明，不是照抄）**：
/// - 采样点公式不同：上游 `build` 是 `stepMs = max(1000, duration ~/ 400)`、
///   `pointCount = ceil(duration/stepMs) + 1`；
/// - 窗宽逐采样点按**局部**密度重算，上游 `_calculateDynamicWindow` 整片算一次；
/// - 平滑轮数 >50/min 用 **2** 轮，上游 `build` 是
///   `density > 50 ? 3 : (density > 20 ? 1 : 0)`（即 3 轮）。
/// - 第 5 步的"归一化到 0..1"只在本地做（上游 `_buildGaussian` 只 `pow(v, 0.8)`）。
///
/// 全部请求失败/无有效弹幕/曲线全 0 时返回 `None`——**调用方据此回退到官方
/// 数据或隐藏进度条**，而不是显示一条平线（那会被误读成"这段没人发弹幕"）。
pub fn density_trend(items: &[Danmaku], duration_ms: i64, params: &TrendParams) -> Option<Vec<f32>> {
    if duration_ms <= 0 || params.samples == 0 {
        return None;
    }
    let usable: Vec<&Danmaku> = items
        .iter()
        .filter(|d| d.mode != 8 && d.mode != 9)
        .filter(|d| d.progress_ms >= 0 && d.progress_ms <= duration_ms)
        .collect();
    if usable.is_empty() {
        return None;
    }

    let max_points = (duration_ms / params.min_step_ms.max(1)).max(1) as usize;
    let n = params.samples.min(max_points).max(2);
    let step = duration_ms as f64 / n as f64;

    // 每采样点局部密度（单位：条/分钟），用于自适应窗宽
    let per_minute = 60_000.0 / step;
    let mut out: Vec<f64> = Vec::with_capacity(n);
    for i in 0..n {
        let t = i as f64 * step;
        // 局部密度：用基准窗内的条数估算
        let local = usable
            .iter()
            .filter(|d| (d.progress_ms as f64 - t).abs() <= params.base_window_ms)
            .count() as f64;
        let density = local * per_minute / (params.base_window_ms / step).max(1.0);
        let mut window = params.base_window_ms / (density / 10.0).max(1.0).sqrt();
        window = window.clamp(2000.0, 20_000.0);
        window = window.min(duration_ms as f64 * 0.12);
        let sigma = (window / 3.0).max(1.0);
        let cutoff = sigma * 3.0;

        let mut value = 0.0;
        for d in &usable {
            let dt = d.progress_ms as f64 - t;
            if dt.abs() > cutoff {
                continue;
            }
            let w = (-(dt * dt) / (2.0 * sigma * sigma)).exp();
            let len = d.content.chars().count().max(1) as f64;
            let size_factor = (d.fontsize as f64 / 25.0).clamp(0.7, 2.5);
            value += len.sqrt() * size_factor.powf(1.5) * w;
        }
        out.push(value);
    }

    let max = out.iter().cloned().fold(0.0, f64::max);
    if !(max > 0.0) {
        return None;
    }
    for v in &mut out {
        *v = (*v / max).clamp(0.0, 1.0).powf(0.8);
    }
    // 平滑：整片密度越高，平滑轮数越多（低频区不糊掉细节）。
    // 这里算的是**整片平均密度（条/分钟）** = 条数 × 每分钟采样点数 / 采样点数
    // = 条数 × 60_000 / 时长毫秒（`per_minute = 60_000 / step`，且 `step * n` 就是时长）。
    let total_per_min = usable.len() as f64 * per_minute / n as f64;
    let rounds = if total_per_min > 50.0 {
        2
    } else if total_per_min > 20.0 {
        1
    } else {
        0
    };
    for _ in 0..rounds {
        out = smooth_once(&out);
    }
    Some(out.into_iter().map(|v| v as f32).collect())
}

/// 一次 `[0.25, 0.5, 0.25]` 卷积（端点用自身复制，避免边界塌陷）。
fn smooth_once(src: &[f64]) -> Vec<f64> {
    let n = src.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let prev = if i == 0 { src[0] } else { src[i - 1] };
        let next = if i + 1 >= n { src[n - 1] } else { src[i + 1] };
        out.push(0.25 * prev + 0.5 * src[i] + 0.25 * next);
    }
    out
}

// ===================== 五、调试工具（对拍用） =====================

/// 逐级判定的诊断输出（对应 PiliNara `tool/danmaku_merge_debug.dart` 的
/// `compare <句A> <句B>`）：打印归一化结果、各级距离、阈值与命中级别。
///
/// 保留在库里的理由：调参（`max_distance` / `max_cosine` / `use_pinyin`）时
/// 必须有手段看清"为什么这两句没被合并"，否则只能靠猜。
pub fn explain(a: &str, b: &str, params: &MergeParams) -> String {
    let pa = Prepared::new(a, params.use_pinyin);
    let pb = Prepared::new(b, params.use_pinyin);
    let threshold = params.max_distance_for(pa.char_len, pb.char_len);
    let dist = char_distance(&pa, &pb);
    let cos = gram_cosine(&pa, &pb);
    let m = params.matches(&pa, &pb);
    let pinyin_line = match (&pa.pinyin_freq, &pb.pinyin_freq) {
        (Some(fa), Some(fb)) => format!(
            "拼音距离 = {}（token {} / {}，允许上限 {}）\n",
            bag_distance(fa, fb),
            pa.pinyin_len,
            pb.pinyin_len,
            params.max_distance_for(pa.pinyin_len, pb.pinyin_len)
        ),
        _ => "拼音级 = 未启用\n".to_string(),
    };
    format!(
        "A 归一化 = {:?}\nB 归一化 = {:?}\n字符距离 = {dist}（允许上限 {threshold}）\n\
         {pinyin_line}2-gram 余弦 = {cos}（命中条件 ≥ {}）\n结论 = {m:?}",
        pa.normalized, pb.normalized, params.max_cosine
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dm(progress_ms: i64, content: &str) -> Danmaku {
        Danmaku {
            id: progress_ms,
            progress_ms,
            mode: 1,
            pool: 0,
            fontsize: 25,
            color: 0xFFFFFF,
            content: content.to_string(),
            // 发送者元数据：缺省 = "该来源不提供"（与点播 XML 的实际情形一致，
            // 见 `api/video.rs::raw_from_xml` 与它的测试）。
            user_id: String::new(),
            user_name: String::new(),
            user_level: 0,
        }
    }

    /// 带发送者元数据的条目：身份与文本一起进合并，用来钉住"合并后身份跟着
    /// 代表走"这条契约（见 [`Cluster::finish`]）。
    fn dm_with_sender(progress_ms: i64, content: &str, id: &str, name: &str, level: u32) -> Danmaku {
        Danmaku {
            user_id: id.to_string(),
            user_name: name.to_string(),
            user_level: level,
            ..dm(progress_ms, content)
        }
    }

    // ---- 归一化 ----

    #[test]
    fn normalize_strips_trailing_punct_and_folds_width() {
        assert_eq!(normalize("啊啊啊。！?"), "啊啊啊");
        assert_eq!(normalize("  哈哈哈  "), "哈哈哈");
        // 全角 ASCII → 半角
        assert_eq!(normalize("Ｈｅｌｌｏ！"), "hello");
        // 全角句读也折半角后再被剥（顺序：先剥尾标点，故 。在折叠前已被剥）
        assert_eq!(normalize("你好，世界。"), "你好,世界");
    }

    #[test]
    fn normalize_keeps_original_when_all_punct() {
        // 兜底：全标点不得变成空串
        assert!(!normalize("。。。").is_empty());
    }

    #[test]
    fn normalize_removes_cjk_inner_spaces_but_keeps_latin() {
        assert_eq!(normalize("你 好"), "你好");
        assert_eq!(normalize("hello world"), "hello world");
    }

    #[test]
    fn normalize_regularizes_repeated_digits() {
        // 两条固定规则（与 PiliNara 逐条对齐）：长度不限，都折叠到同一结果
        assert_eq!(normalize("2333"), "23333");
        assert_eq!(normalize("23333"), "23333");
        assert_eq!(normalize("233333"), "23333");
        assert_eq!(normalize("6666"), "66666");
        assert_eq!(normalize("666"), "66666");
        assert_eq!(normalize("66666"), "66666"); // 已规整的串再归一化保持稳定
        // **不扩展成任意全同数字**：888/222 是可能带语义的数字弹幕
        assert_eq!(normalize("888"), "888");
        assert_eq!(normalize("222"), "222");
        // 非整串不触发（避免误伤 1233 / 6668）
        assert_eq!(normalize("1233"), "1233");
        assert_eq!(normalize("6668"), "6668");
        // "2 开头 + 2 个 3" 是下界（233 不触发），与 ^23{2,}$ 一致
        assert_eq!(normalize("233"), "233");
    }

    // ---- 相似度 ----

    #[test]
    fn exact_match_after_normalize() {
        let p = MergeParams::default();
        let a = Prepared::new("哈哈哈哈。", false);
        let b = Prepared::new("哈哈哈哈!!!", false);
        assert_eq!(p.matches(&a, &b), Matches::Exact);
    }

    #[test]
    fn distance_match_allows_one_char_diff() {
        let p = MergeParams::default();
        let a = Prepared::new("这话说得太对了", false);
        let b = Prepared::new("这话说的太对了", false);
        assert_eq!(p.matches(&a, &b), Matches::Distance);
    }

    #[test]
    fn char_distance_is_symmetric_and_counts_both_directions() {
        // 回归：距离级必须是对称的并集 `Σ|a-b|`（上游 `_bagDistance` 里用
        // `.abs()`）。旧实现第一趟只在 `b[k] < a[k]` 时累加、第二趟又只补
        // "b 独有的 key"，于是 `b[k] > a[k]` 的方向整个被漏掉：同一对文本
        // 两个方向给出不同的值，而且总取偏小的那个 ⇒ 比上游更容易合并。
        let a = Prepared::new("哈哈哈哈", false);
        let b = Prepared::new("哈哈哈哈哈", false);
        // 旧实现：a→b = 0（漏掉"哈"多出来的那一个），b→a = 1
        assert_eq!(char_distance(&a, &b), 1);
        assert_eq!(char_distance(&b, &a), 1, "距离必须对称");

        // 长句侧：5 个共享字各差 1，再加一个只在长句里出现的"啊"
        let c = Prepared::new("主播好厉害", false);
        let d = Prepared::new("主播好厉害啊主播好厉害", false);
        assert_eq!(char_distance(&c, &d), 6);
        assert_eq!(char_distance(&d, &c), 6, "距离必须对称");

        // 无公共字符时等于两侧长度之和（这时两个方向本来就相等）
        let e = Prepared::new("前方高能预警", false);
        let f = Prepared::new("完全无关内容", false);
        assert_eq!(char_distance(&e, &f), (e.char_len + f.char_len) as u32);
    }

    // ---- 拼音（谐音）级 ----

    #[test]
    fn pinyin_tokens_are_one_per_char_and_keep_non_cjk() {
        // 一个汉字一个 token（多音字**不展开**，见 `pinyin_tokens` 的说明：
        // 展开会把罕见读音混进来——实测"耗"一个字就能炸出 6 个 token，
        // "耗子尾汁"变成 10 个 token，bag distance 从此不再是"读音有多近"）
        assert_eq!(pinyin_tokens("耗子尾汁").len(), 4);
        // 非汉字按码位原样进 token
        assert_eq!(pinyin_tokens("hi你").len(), 3);
        // 空串 → 空 token
        assert!(pinyin_tokens("").is_empty());
    }

    #[test]
    fn pinyin_level_merges_real_homophone_pairs() {
        let p = MergeParams::default();
        // ① 耗子尾汁 / 好自为之（经典谐音）：4 个字全换 → 字符距离 8、
        //    len_sum=8 < 10 → 阈值 3 → 字符级不命中；2-gram 完全不同 → 余弦不命中；
        //    拼音序列完全相同（hao zi wei zhi）→ 只有拼音级能抓住
        let a = Prepared::new("耗子尾汁", true);
        let b = Prepared::new("好自为之", true);
        let no_pinyin_a = Prepared::new("耗子尾汁", false);
        let no_pinyin_b = Prepared::new("好自为之", false);
        assert_eq!(p.matches(&no_pinyin_a, &no_pinyin_b), Matches::No);
        assert_eq!(p.matches(&a, &b), Matches::Pinyin);

        // ② 蚌埠住了 / 绷不住了：蚌的常用读音 bàng 与"绷"bēng 只差一个音节
        //    （音节距离 1 ≤ 阈值 3），字符级则因 4 个字里换了 2 个而不达标
        let c = Prepared::new("蚌埠住了", true);
        let d = Prepared::new("绷不住了", true);
        assert_eq!(p.matches(&c, &d), Matches::Pinyin);

        // ③ 关掉开关 → 同一对退回到"不相似"
        let off = MergeParams {
            use_pinyin: false,
            ..Default::default()
        };
        assert_eq!(off.matches(&a, &b), Matches::No);
    }

    #[test]
    fn pinyin_level_does_not_merge_unrelated_text() {
        let p = MergeParams::default();
        // 音节相近但差异远超阈值（长度和 15 → 阈值 5，实际音节距离 13）
        let a = Prepared::new("今天天气真不错", true);
        let b = Prepared::new("明天要考试了好烦", true);
        assert_ne!(p.matches(&a, &b), Matches::Pinyin);
        // 完全不同的谐音相似度（ha vs he）
        let c = Prepared::new("哈哈哈哈", true);
        let d = Prepared::new("呵呵呵呵", true);
        assert_ne!(p.matches(&c, &d), Matches::Pinyin);
    }

    #[test]
    fn pinyin_level_runs_after_char_distance_level() {
        // 顺序 = PiliNara similarity_matcher.dart:16-80：能用更便宜的字符级
        // 判出来时不该"升级"成拼音级（诊断输出会显示错误的命中原因）
        let p = MergeParams::default();
        let a = Prepared::new("这话说得太对了", true);
        let b = Prepared::new("这话说的太对了", true);
        assert_eq!(p.matches(&a, &b), Matches::Distance);
    }

    #[test]
    fn short_text_uses_scaled_threshold() {
        let p = MergeParams::default();
        // 长度和 3 < min_danmaku_size(10) → 阈值收缩为 floor(5*3/10)=1
        assert_eq!(p.max_distance_for(1, 2), 1);
        // 长句用满额阈值
        assert_eq!(p.max_distance_for(10, 10), 5);
        // "对" vs "对呀"：距离 1 ≤ 1 → 相似
        assert_eq!(
            p.matches(&Prepared::new("对", false), &Prepared::new("对呀", false)),
            Matches::Distance
        );
    }

    #[test]
    fn cosine_catches_small_addition() {
        // 关掉距离级（max_distance=0）逼出余弦级：两句等长、只差一个形容词
        // （"很好玩"/"超好玩"），频次距离 2 > 0，但 2-gram 大量重合
        // （实测余弦 ≈63 ≥ 45）→ 应判相似。
        // 注意这是**参数依赖**的结论：把 max_cosine 调到 70 以上这组就不再相似。
        let p = MergeParams {
            max_distance: 0,
            ..Default::default()
        };
        let a = Prepared::new("这个游戏真的很好玩", false);
        let b = Prepared::new("这个游戏真的超好玩", false);
        assert_eq!(p.matches(&a, &b), Matches::Cosine);
        // 严格阈值下同一组不再相似
        let strict = MergeParams {
            max_distance: 0,
            max_cosine: 70,
            ..Default::default()
        };
        assert_eq!(strict.matches(&a, &b), Matches::No);
    }

    #[test]
    fn length_gate_only_skips_the_char_level() {
        // 长度门 `|Δlen| <= 折算阈值` **只包住字符距离那一级**，与上游
        // `similarity_matcher.dart:33-44` 同构（门没过时 `charDist` 保持 null，
        // 拼音级/余弦级照做）。旧实现把"门没过"直接当成整条判定失败
        // （`return Matches::No`），比上游更严——这里钉住改正后的语义。
        let p = MergeParams {
            max_distance: 0,
            ..Default::default()
        };
        let a = Prepared::new("哈哈哈哈", false);
        let b = Prepared::new("哈哈哈哈哈", false);
        // 前提：折算阈值 0；距离级确实不达标（1 > 0）；余弦满分
        assert_eq!(p.max_distance_for(a.char_len, b.char_len), 0);
        assert!((a.char_len as i64 - b.char_len as i64).unsigned_abs() > 0);
        assert_eq!(char_distance(&a, &b), 1);
        assert_eq!(gram_cosine(&a, &b), 100);
        // 门没过 ⇒ 只跳过距离级；余弦级照常执行 ⇒ 判相似（修正前是 No）
        assert_eq!(p.matches(&a, &b), Matches::Cosine);
        // 把距离阈值放开后同一组由距离级接住（命中级别回到更便宜的 Distance）
        let loose = MergeParams {
            max_distance: 5,
            ..Default::default()
        };
        assert_eq!(loose.matches(&a, &b), Matches::Distance);
    }

    #[test]
    fn length_gate_does_not_block_cosine_level() {
        // 长度门修正的直接回归：`|Δlen| > 阈值` 的一对仍能被**余弦级**接住。
        // 样本："主播好厉害"（5 字）vs "主播好厉害啊主播好厉害"（11 字）：
        // 长度差 6 > 折算阈值 5（长度和 16 ≥ min_danmaku_size 10 ⇒ 用满额阈值），
        // 字符距离 6 同样不达标，但两句共享 5 个 2-gram，余弦 = 85 ≥ 45。
        // 修正前：长度门直接 `return Matches::No`，余弦级永远不会被执行；
        // 修正后：命中 [`Matches::Cosine`]——上游 `similarity_matcher.dart:33-44`
        // 只把 charDist 的计算门住，这就是与它同构的结果。
        let p = MergeParams::default();
        let a = Prepared::new("主播好厉害", false);
        let b = Prepared::new("主播好厉害啊主播好厉害", false);
        assert_eq!((a.char_len, b.char_len), (5, 11));
        let threshold = p.max_distance_for(a.char_len, b.char_len);
        assert_eq!(threshold, 5);
        assert!(
            (a.char_len as i64 - b.char_len as i64).unsigned_abs() > threshold as u64,
            "前提：长度差必须超过折算阈值（否则测不到这条门）"
        );
        assert!(
            char_distance(&a, &b) > threshold as u32,
            "前提：字符距离级必须不达标"
        );
        assert!(
            gram_cosine(&a, &b) >= p.max_cosine,
            "前提：余弦必须达标"
        );
        // 这一对没建拼音表（`Prepared::new(.., false)`）⇒ 拼音级不可能接住，
        // 唯一能把它们判相似的就是余弦级
        assert_eq!(p.matches(&a, &b), Matches::Cosine);
    }

    #[test]
    fn no_common_char_guard_skips_cosine() {
        // 无任何公共字符时守卫短路（余弦必然为 0，不必再算）
        let p = MergeParams {
            max_distance: 5,
            ..Default::default()
        };
        let a = Prepared::new("前方高能预警", false);
        let b = Prepared::new("完全无关内容", false);
        assert_eq!(char_distance(&a, &b), (a.char_len + b.char_len) as u32);
        assert_eq!(gram_cosine(&a, &b), 0);
        assert_eq!(p.matches(&a, &b), Matches::No);
    }

    #[test]
    fn cosine_disabled_above_100() {
        let p = MergeParams {
            max_distance: 0,
            max_cosine: 101,
            ..Default::default()
        };
        let a = Prepared::new("完全不同的两句话内容差异很大", false);
        let b = Prepared::new("另一个毫不相干的说法在这里", false);
        assert_eq!(p.matches(&a, &b), Matches::No);
    }

    #[test]
    fn unrelated_texts_do_not_match() {
        let p = MergeParams::default();
        let a = Prepared::new("前方高能预警", false);
        let b = Prepared::new("这段的背景音乐真好听", false);
        assert_eq!(p.matches(&a, &b), Matches::No);
    }

    // ---- 聚类 ----

    #[test]
    fn merges_repeats_within_window() {
        let p = MergeParams::default();
        let items = vec![
            dm(1000, "哈哈哈哈"),
            dm(2000, "哈哈哈哈"),
            dm(3000, "哈哈哈哈哈"),
        ];
        let out = merge(&items, &p);
        assert_eq!(out.len(), 1, "三条应并为一条");
        assert_eq!(out[0].count, 3);
        // 时间取 20% 位：floor(3*20/100)=0 → 第一条
        assert_eq!(out[0].item.progress_ms, 1000);
    }

    #[test]
    fn exact_same_text_prefers_the_cluster_that_already_has_it() {
        // 上游 `clusterer.dart:115-134` 的判定是**两段**：先查 `exactMatchMap`
        // （精确相同的簇）命中即并入，未命中才顺序扫描活动簇。构造：
        //   - 簇 ① 的簇首 "这个游戏真的超好玩"，中间有一条"只靠余弦级进来的"
        //     成员 "这个游戏真的很好玩"（关掉距离级、也不建拼音表 ⇒ 只剩余弦级，
        //     见下面的前提断言）；
        //   - 簇 ② 是一条无关文本，在它之后建起来。
        // 第 4 条与那条余弦成员**完全相同**，必须并进簇 ①（它自己的精确簇），
        // 而不是新建第三个簇、也不是被别的簇截胡。
        //
        // 诚实说明：这条断言的**结果**用"只有相似度扫描、不装精确索引"的写法
        // 也会得到——扫描只与簇首 root 比，而"精确相同的簇"的簇首必然也命中
        // 同文本候选（成员要么由 root 匹配进来、要么自己就是 root），且新簇一律
        // 追加在队尾，所以精确簇在扫描里也永远排在别的簇之前。也就是说这段
        // 快路径省掉的是**比较次数**（常见刷屏场景里以 O(1) 查表取代 O(活动簇数)
        // 次相似度计算），不是判定结果。本测试钉住的是"并入了哪个簇"这一精度。
        let p = MergeParams {
            max_distance: 0,
            use_pinyin: false,
            ..Default::default()
        };
        // 前提：这两句只能靠余弦级相似（长度相同、只有 1 个字不同）
        let root = Prepared::new("这个游戏真的超好玩", false);
        let twin = Prepared::new("这个游戏真的很好玩", false);
        assert_eq!(p.matches(&root, &twin), Matches::Cosine);

        let items = vec![
            dm(1_000, "这个游戏真的超好玩"), // 簇 ①
            dm(2_000, "哈哈哈哈"),           // 簇 ②（与 ① 无公共字）
            dm(3_000, "这个游戏真的很好玩"), // 余弦 → 并入簇 ①，并登记精确键
            dm(4_000, "这个游戏真的很好玩"), // 精确相同 → 必须并进簇 ①
        ];
        let out = merge(&items, &p);
        assert_eq!(out.len(), 2, "只应有两个簇");
        let merged = out.iter().find(|m| m.count == 3).expect("簇 ① 应有三条");
        assert_eq!(merged.item.progress_ms, 1_000, "代表时间取 20% 位 = 簇首那条");
        assert_eq!(
            merged.item.content, "这个游戏真的很好玩",
            "文本取 running-max 选出的写法（同写法的后到者）"
        );
        assert_eq!(out.iter().filter(|m| m.count == 1).count(), 1, "簇 ② 只有一条");
    }

    #[test]
    fn does_not_merge_across_window() {
        let p = MergeParams {
            window_ms: 5_000,
            ..Default::default()
        };
        let items = vec![dm(1_000, "哈哈哈哈"), dm(9_000, "哈哈哈哈")];
        let out = merge(&items, &p);
        assert_eq!(out.len(), 2, "超出时间窗不得合并");
        assert!(out.iter().all(|m| m.count == 1));
    }

    #[test]
    fn window_boundary_is_inclusive() {
        // 恰好落在窗口边界（差值 == window）仍应合并
        let p = MergeParams {
            window_ms: 5_000,
            ..Default::default()
        };
        let items = vec![dm(1_000, "哈哈哈哈"), dm(6_000, "哈哈哈哈")];
        assert_eq!(merge(&items, &p).len(), 1);
    }

    #[test]
    fn modes_are_bucketed_apart() {
        let p = MergeParams::default();
        let mut top = dm(1000, "哈哈哈哈");
        top.mode = 5; // 顶部弹幕
        let items = vec![dm(1000, "哈哈哈哈"), top];
        let out = merge(&items, &p);
        assert_eq!(out.len(), 2, "cross_mode=false 时不同 mode 不合并");

        let p_cross = MergeParams {
            cross_mode: true,
            ..Default::default()
        };
        assert_eq!(merge(&items, &p_cross).len(), 1);
    }

    #[test]
    fn skips_advanced_subtitle_and_bottom_by_params() {
        let p = MergeParams::default();
        let mut adv = dm(1000, "哈哈哈哈");
        adv.mode = 7; // skip_advanced 默认 true
        let mut sub = dm(1000, "哈哈哈哈");
        sub.pool = 1; // skip_subtitle 默认 true
        let mut bas = dm(1000, "哈哈哈哈");
        bas.mode = 9; // mode 8/9 无条件跳过
        let mut bottom = dm(1000, "哈哈哈哈");
        bottom.mode = 4; // skip_bottom 默认 false → 允许参与

        let items = vec![adv, sub, bas, bottom, dm(1000, "哈哈哈哈")];
        let out = merge(&items, &p);
        // 高级 / 字幕 / BAS 各自透传（count=1）；底部与滚动分属不同 mode 桶
        // （cross_mode 默认 false）→ 也不合并，故 5 条互不相干
        assert_eq!(out.len(), 5);
        assert!(out.iter().all(|m| m.count == 1));
    }

    #[test]
    fn bottom_danmaku_merges_with_itself_when_not_skipped() {
        // 底部弹幕默认可参与合并：同模式的两条底部弹幕应合并
        let p = MergeParams::default();
        let mut b1 = dm(1_000, "哈哈哈哈哈");
        b1.mode = 4;
        let mut b2 = dm(2_000, "哈哈哈哈哈");
        b2.mode = 4;
        let out = merge(&[b1, b2], &p);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].count, 2);

        // 打开 skip_bottom 后各自透传
        let skip = MergeParams {
            skip_bottom: true,
            ..Default::default()
        };
        let mut c1 = dm(1_000, "哈哈哈哈哈");
        c1.mode = 4;
        let mut c2 = dm(2_000, "哈哈哈哈哈");
        c2.mode = 4;
        let out2 = merge(&[c1, c2], &skip);
        assert_eq!(out2.len(), 2);
    }

    #[test]
    fn empty_text_is_not_merged() {
        let p = MergeParams::default();
        let items = vec![dm(1000, "。。。"), dm(1000, "！？")];
        let out = merge(&items, &p);
        assert_eq!(out.len(), 2, "空文本不得互相合并");
    }

    #[test]
    fn representative_uses_percentile_and_most_frequent_text() {
        let p = MergeParams {
            representative_percent: 50,
            ..Default::default()
        };
        let items = vec![
            dm(1_000, "哈哈哈"),
            dm(2_000, "哈哈哈哈哈"),
            dm(3_000, "哈哈哈"),
        ];
        let out = merge(&items, &p);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].count, 3);
        // 50% 位：floor(3*50/100)=1 → 第二条的时间
        assert_eq!(out[0].item.progress_ms, 2_000);
        // 文本取最高频（"哈哈哈" 出现 2 次）
        assert_eq!(out[0].item.content, "哈哈哈");
    }

    #[test]
    fn representative_text_tie_keeps_the_later_writer() {
        // 文本选择与上游 `clusterer.dart:235-256` 的 `_chooseText` 同构：单遍
        // running-max 累加器——**严格更大**才重置候选列表、**相等**则追加。
        // 两个可观测后果：
        //   ① 并列（两种写法计数相同）时留下的是**后到者**（最后把计数推高到
        //      bestCount 的那条），不是字典序最小者；
        //   ② 同一写法的多次出现里，只有"最后一次把计数推高"的那条进候选，
        //      早先那几条被丢弃。
        // 旧实现（最高频归一化文本 + 并列取字典序最小 + 全部出现里取长度上中位）
        // 这两处都会给出**不同**答案，见下面对照注释。
        let p = MergeParams::default(); // 20% 位 = 索引 0

        // ① 并列：X×2 与 Y×2 交替 ⇒ 上游取 Y（后到者），旧实现取 X（字典序小）
        let tie = vec![
            dm(1_000, "哈哈哈"),
            dm(2_000, "哈哈哈哈哈哈"),
            dm(3_000, "哈哈哈"),
            dm(4_000, "哈哈哈哈哈哈"),
        ];
        let out = merge(&tie, &p);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].count, 4);
        assert_eq!(out[0].item.content, "哈哈哈哈哈哈", "并列时取后到者");

        // ② 同写法的多次出现：候选只剩"最后一次推高计数"的那条原始文本
        let reset = vec![
            dm(1_000, "哈哈哈。"),   // 归一化仍是 "哈哈哈"
            dm(2_000, "哈哈哈哈哈"), // 另一种写法，计数暂时并列
            dm(3_000, "哈哈哈"),     // "哈哈哈" 计数到 2 → 重置候选
        ];
        let out2 = merge(&reset, &p);
        assert_eq!(out2.len(), 1);
        assert_eq!(out2[0].count, 3);
        // 旧实现会取 "哈哈哈。"（该归一化文本两条里较长的那条）
        assert_eq!(out2[0].item.content, "哈哈哈");
    }

    // ---- 发送者元数据的搬运（合并引擎只负责"别丢、别混"，不参与判定）----

    #[test]
    fn merge_keeps_representative_sender_metadata() {
        // 三条同文本、不同发送者：合并成一条后，身份必须是**代表位置那条**
        // 自己的（20% 位 = 索引 0），既不能是簇内别条，也不能是"取第一个非空
        // 值"之类的混合结果（见 `Cluster::finish` 的取舍说明）。
        let p = MergeParams::default();
        let items = vec![
            dm_with_sender(1_000, "哈哈哈哈", "hash-a", "甲", 5),
            dm_with_sender(2_000, "哈哈哈哈哈", "hash-b", "乙", 6),
            dm_with_sender(3_000, "哈哈哈哈", "hash-c", "丙", 3),
        ];
        let out = merge(&items, &p);
        assert_eq!(out.len(), 1, "三条应并为一条");
        assert_eq!(out[0].count, 3);
        assert_eq!(out[0].item.user_id, "hash-a");
        assert_eq!(out[0].item.user_name, "甲");
        assert_eq!(out[0].item.user_level, 5);
        // 文本那一半走的是"最高频写法"（与身份不同源），这里顺便钉住两者可以
        // 来自不同条目——这正是取舍的代价，不是 bug：
        // "哈哈哈哈" ×2 → 上中位仍是"哈哈哈哈"
        assert_eq!(out[0].item.content, "哈哈哈哈");

        // 代表位置换人（50% 位 = 索引 1），身份必须跟着一起换——证明取的是
        // "代表自己的那一份"，而不是恒取簇首/第一条
        let p50 = MergeParams {
            representative_percent: 50,
            ..Default::default()
        };
        let out50 = merge(&items, &p50);
        assert_eq!(out50.len(), 1);
        assert_eq!(out50[0].item.user_id, "hash-b");
        assert_eq!(out50[0].item.user_name, "乙");
        assert_eq!(out50[0].item.user_level, 6);
    }

    #[test]
    fn passthrough_keeps_sender_metadata_untouched() {
        // 两条"不参与合并"的透传路径：按开关跳过的（pool=1 的字幕弹幕，
        // `skip_subtitle` 默认 true）与归一化后为空的（全是标点）。它们的
        // 身份不得被清零——宿主正是要靠它跑用户级屏蔽规则。
        let p = MergeParams::default();
        let mut subtitle = dm_with_sender(1_000, "字幕党在此", "hash-sub", "字幕君", 4);
        subtitle.pool = 1; // skip_subtitle 默认 true
        let punct_only = dm_with_sender(2_000, "。。。", "hash-empty", "标点君", 2);

        let out = merge(&[subtitle, punct_only], &p);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|m| m.count == 1));
        assert_eq!(out[0].item.user_id, "hash-sub");
        assert_eq!(out[0].item.user_name, "字幕君");
        assert_eq!(out[0].item.user_level, 4);
        assert_eq!(out[1].item.user_id, "hash-empty");
        assert_eq!(out[1].item.user_name, "标点君");
        assert_eq!(out[1].item.user_level, 2);
    }

    #[test]
    fn unknown_sender_metadata_stays_empty_through_merge() {
        // 来源不提供（空串/0）时，合并不得把它变成任何"脏值"：既不能编造，
        // 也不能从同簇的其他条目借一个（借了就是冒充发送者）。
        let p = MergeParams::default();
        let items = vec![
            dm(1_000, "哈哈哈哈"), // 未知发送者
            dm_with_sender(2_000, "哈哈哈哈哈", "hash-b", "乙", 6),
            dm(3_000, "哈哈哈哈"), // 未知发送者
        ];
        let out = merge(&items, &p);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].count, 3);
        // 代表位置（20% 位 = 索引 0）是未知发送者那条 → 三个字段如实为空/0
        assert!(out[0].item.user_id.is_empty(), "{}", out[0].item.user_id);
        assert!(out[0].item.user_name.is_empty(), "{}", out[0].item.user_name);
        assert_eq!(out[0].item.user_level, 0);
    }

    #[test]
    fn output_is_sorted_by_progress() {
        let p = MergeParams::default();
        let items = vec![dm(100, "aaa"), dm(200, "bbb"), dm(300, "ccc")];
        let out = merge(&items, &p);
        let times: Vec<i64> = out.iter().map(|m| m.item.progress_ms).collect();
        let mut sorted = times.clone();
        sorted.sort();
        assert_eq!(times, sorted);
    }

    #[test]
    fn fontsize_and_rate_follow_pakku_curve() {
        // pakku 默认：门槛 5、对数底 5（`post_combine.ts:13-15`）
        let p = MergeParams::default();
        for count in 1..=5 {
            assert_eq!(p.enlarge_rate(count), 1.0, "门槛内倍率必须是 1.0");
            assert_eq!(p.fontsize_for(count), BASE_FONTSIZE);
        }
        // 曲线对齐 `pakku-port-spec.md` §1.10 的表（rate = ln(count)/ln(5)）
        let rate6 = (6f64).ln() / (5f64).ln();
        assert!((p.enlarge_rate(6) - rate6).abs() < 1e-12);
        assert_eq!(p.fontsize_for(6), (BASE_FONTSIZE * rate6).ceil()); // 16.7 → 17
        // count=100 → 2.8614 → 15×2.8614 = 42.9 → 43
        assert_eq!(p.fontsize_for(100), 43.0);
        // 单调不减且恒 ≥ 基准（宿主按 `ceil(源字号×倍率)` 落地，这是硬不变量）
        let mut prev = 0.0;
        for count in 1..=500 {
            let rate = p.enlarge_rate(count);
            let v = p.fontsize_for(count);
            assert!(rate >= 1.0, "count={count} 倍率 {rate} < 1");
            assert!(v >= BASE_FONTSIZE, "count={count} 字号 {v} 低于基准");
            assert!(v >= prev, "count={count} 字号 {v} 比上一档 {prev} 小");
            prev = v;
        }
        let off = MergeParams {
            enlarge: false,
            ..Default::default()
        };
        assert_eq!(off.fontsize_for(100), BASE_FONTSIZE);
        assert_eq!(off.enlarge_rate(100), 1.0);
        // 对数底调大（PiliNara 设置页上限 10）时也不得缩到 1.0 以下
        let flat = MergeParams {
            enlarge_log_base: 10.0,
            ..Default::default()
        };
        assert_eq!(flat.enlarge_rate(6), 1.0);
        assert_eq!(flat.fontsize_for(6), BASE_FONTSIZE);
        // PiliNara 的门槛/底（7/7）作为对照仍在：8 条才刚过门槛
        let pilinara = MergeParams {
            enlarge_threshold: 7,
            enlarge_log_base: 7.0,
            ..Default::default()
        };
        assert_eq!(pilinara.enlarge_rate(7), 1.0);
        assert!(pilinara.enlarge_rate(8) > 1.0);
    }

    #[test]
    fn count_mark_matches_pakku_formats() {
        let p = MergeParams::default(); // 下标 + 前缀 + 门槛 1
        assert_eq!(apply_count_mark("哈哈哈哈", 2, &p), "₍₂₎哈哈哈哈");
        assert_eq!(apply_count_mark("哈哈哈哈", 1, &p), "哈哈哈哈", "不超门槛不改文本");
        assert_eq!(apply_count_mark("文本", 10, &p), "₍₁₀₎文本");
        assert_eq!(apply_count_mark("文本", 120, &p), "₍₁₂₀₎文本");

        let suffix = MergeParams {
            mark_position: CountMarkPosition::Suffix,
            ..Default::default()
        };
        assert_eq!(apply_count_mark("哈哈哈哈", 2, &suffix), "哈哈哈哈₍₂₎");

        let bracketed = MergeParams {
            mark_style: CountMarkStyle::Bracketed,
            ..Default::default()
        };
        assert_eq!(apply_count_mark("哈哈哈哈", 2, &bracketed), "[x2]哈哈哈哈");

        let off = MergeParams {
            mark_position: CountMarkPosition::Off,
            ..Default::default()
        };
        assert_eq!(apply_count_mark("哈哈哈哈", 9, &off), "哈哈哈哈");

        let strict = MergeParams {
            mark_threshold: 7,
            ..Default::default()
        };
        assert_eq!(apply_count_mark("x", 7, &strict), "x");
        assert_eq!(apply_count_mark("x", 8, &strict), "₍₈₎x");
    }

    #[test]
    fn subscript_digits_use_the_unicode_block() {
        assert_eq!(to_subscript(0), "₀");
        assert_eq!(to_subscript(9), "₉");
        assert_eq!(to_subscript(10), "₁₀");
        assert_eq!(to_subscript(120), "₁₂₀");
    }

    #[test]
    fn mode_elevation_needs_cross_mode_to_do_anything() {
        // 默认 `cross_mode=false`：分桶已经保证簇内同 mode → 提升是 no-op。
        // 这一点必须测出来并写进注释，否则将来有人以为"模式提升已经生效"。
        let p = MergeParams::default();
        let mut bottom = dm(0, "666");
        bottom.mode = 4;
        let out = merge(&[bottom, dm(100, "666"), dm(200, "666")], &p);
        assert_eq!(out.len(), 2, "mode 4 与 mode 1 分属两桶，不合并");
        let bottom_out = out.iter().find(|m| m.item.mode == 4).expect("底部那条");
        assert_eq!(bottom_out.count, 1, "底部弹幕自己成簇，没有被提升过");
        let scroll_out = out.iter().find(|m| m.item.mode == 1).expect("滚动那条");
        assert_eq!(scroll_out.count, 2, "两条滚动合并");

        // 打开 cross_mode：滚动与底部进同一桶，簇内含 mode4 → 代表提升为底部
        let cross = MergeParams {
            cross_mode: true,
            ..Default::default()
        };
        let mut bottom2 = dm(0, "666");
        bottom2.mode = 4;
        let merged = merge(&[bottom2, dm(100, "666"), dm(200, "666")], &cross);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].count, 3);
        assert_eq!(merged[0].item.mode, 4, "含底部 → 提升为底部");

        // 只含顶部 → 提升为顶部；底部优先于顶部
        let mut top = dm(0, "777");
        top.mode = 5;
        let only_top = merge(&[top, dm(100, "777"), dm(200, "777")], &cross);
        assert_eq!(only_top[0].item.mode, 5);
        let mut b = dm(0, "888");
        b.mode = 4;
        let mut t = dm(100, "888");
        t.mode = 5;
        let both = merge(&[b, t, dm(200, "888")], &cross);
        assert_eq!(both[0].item.mode, 4, "底部优先");

        // 关掉提升 → 保持代表位置那条的 mode（20% 位 = 索引 0 的滚动那条）
        let no_elev = MergeParams {
            cross_mode: true,
            mode_elevation: false,
            ..Default::default()
        };
        let mut b3 = dm(100, "999");
        b3.mode = 4;
        let plain = merge(&[dm(0, "999"), b3, dm(200, "999")], &no_elev);
        assert_eq!(plain[0].item.mode, 1, "代表位置（20% 位）是滚动那条");
    }

    #[test]
    fn show_count_follows_mark_threshold() {
        let p = MergeParams::default(); // mark_threshold = 1
        let items = vec![dm(1_000, "哈哈哈"), dm(2_000, "哈哈哈")];
        let out = merge(&items, &p);
        assert!(out[0].show_count, "count 2 > 1 应显示条数");
        // 单条不显示
        let one = merge(&[dm(1_000, "哈哈哈")], &p);
        assert!(!one[0].show_count);
    }

    // ---- 高能曲线 ----

    #[test]
    fn trend_is_none_for_no_data() {
        assert!(density_trend(&[], 60_000, &TrendParams::default()).is_none());
        // 全部是代码弹幕 → 无有效数据
        let mut m = dm(1_000, "x");
        m.mode = 8;
        assert!(density_trend(&[m], 60_000, &TrendParams::default()).is_none());
    }

    #[test]
    fn trend_normalizes_to_unit_range() {
        let items: Vec<Danmaku> = (0..80)
            .map(|i| dm(i * 500, &format!("弹幕{i}")))
            .collect();
        let curve = density_trend(&items, 60_000, &TrendParams::default()).expect("有曲线");
        assert!(curve.len() >= 2);
        assert!(curve.iter().all(|v| (0.0..=1.0).contains(v)));
        assert!(curve.iter().cloned().fold(0.0, f32::max) > 0.5, "应有峰值");
    }

    #[test]
    fn explain_reports_thresholds() {
        let s = explain("哈哈", "哈哈呀", &MergeParams::default());
        assert!(s.contains("字符距离"));
        assert!(s.contains("结论"));
    }
}
