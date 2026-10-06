//! 弹幕样式（持久化）：用户可调的弹幕外观（字号 / 透明度 / 描边 / 阴影）。
//! 存 `%LOCALAPPDATA%\bili-rs\danmaku_style.json`（`core::storage::data_dir()`；
//! 早期版本写在 `%TEMP%\bili-rs\`，会被磁盘清理清掉，已迁移），调节实时应用 +
//! 保存，重开视频自动重设。
//!
//! B站弹幕**没有全局颜色**（每条弹幕颜色由弹幕数据自带，随发送者选择），
//! 因此样式只覆盖"容器级"外观：字号、透明度、描边、阴影样式。

use serde::{Deserialize, Serialize};

use erika::danmaku::{DanmakuLayoutConfig, DanmakuShadowStyle};
use crate::core::danmaku_merge::MergeParams;
use crate::core::diag::diag;
use crate::core::storage::data_dir;
use std::collections::HashSet;
use std::env::var_os;
use std::fs::create_dir_all;
use std::fs::read_to_string;
use std::fs::write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

/// 首选弹幕字体的**候选表**：`(字体族名, 它在 %WINDIR%\Fonts 下的文件名)`。
///
/// 按"覆盖中文的概率"排序。不再写死单个名字，因为 Windows 各语言版预装的
/// CJK 字体并不相同——简体版是雅黑、繁体版是正黑、日文版是 Yu Gothic、
/// 韩文版是 Malgun Gothic。写死雅黑，一旦落到没装它的系统上，首选字体就会
/// 落空并退到内嵌子集字体（覆盖窄），于是生僻字全部要走回退链。
///
/// 取哪个名字**不影响**内存底噪：这些族各自只有一个文件、都是系统自带的中等
/// 体积 CJK 字体（雅黑 18.8 MB / 正黑 20.4 MB / 宋体 17.5 MB），远比回退链上
/// 可能命中的第三方字体集合（实测单个 111.9 MB）小。
const FONT_CANDIDATES: &[(&str, &str)] = &[
    ("Microsoft YaHei", "msyh.ttc"),     // 简体中文；Win10 起各语言版均预装
    ("Microsoft JhengHei", "msjh.ttc"),  // 繁体中文
    ("SimSun", "simsun.ttc"),            // 宋体，老系统 / 精简版兜底
    ("Yu Gothic", "YuGothR.ttc"),        // 日文版（含常用汉字）
    ("Malgun Gothic", "malgun.ttf"),     // 韩文版（含汉字）
];

/// 首选弹幕字体族：从 [`FONT_CANDIDATES`] 里挑**本机确实装了**的第一个。
///
/// 这一条直接决定常驻内存的大头：首选字体会被内核**一次**读入并常驻；首选
/// 命中不了的字符才走系统字体回退，而回退一旦命中就会把那个**字体文件整份**
/// 读进内存——机器上装了大型 CJK 字体集合时，单个 `.ttc` 就有一百多 MB
/// （实测 Source Han Sans 111.9 MB），且会被多个 face 各占一份。系统自带的
/// CJK 字体覆盖简体中文 + 拉丁 + 常见符号，绝大多数弹幕根本走不到回退。
///
/// 因此**不要**把候选换成"更好看的第三方字体"：首选字体只决定"谁渲染绝大
/// 多数字符"，换成第三方大型字体只会让常驻内存成倍上涨，观感差异极小。
///
/// 探测方式是"字体文件在不在"，而不是用 `fontdb` 扫一遍字体库：Windows 上
/// 族名与文件名的对应是稳定的，而扫库（本机 205 个字体文件）在启动路径上
/// 并不便宜。候选全都找不到时返回空串——内核会退到内嵌子集字体
/// （Erika `load_default_font`），这条兜底一直存在，这里不重复实现。
///
/// 结果缓存：本函数在配置构造路径上（`to_erika`）被反复调用，探测结果在一次
/// 运行内不会变。
fn preferred_font_family() -> String {
    static CACHED: OnceLock<String> = OnceLock::new();
    CACHED
        .get_or_init(|| {
            let Some(fonts_dir) =
                var_os("WINDIR").map(|windir| PathBuf::from(windir).join("Fonts"))
            else {
                return String::new();
            };
            FONT_CANDIDATES
                .iter()
                .find(|(_, file)| fonts_dir.join(file).is_file())
                .map(|(family, _)| (*family).to_string())
                .unwrap_or_default()
        })
        .clone()
}

/// 用户弹幕样式（bili-rs 层模型，独立于 Erika 便于 JSON 持久化）。
///
/// `#[serde(default)]`：新增字段（`block_words`）后，旧配置文件缺字段时按默认值
/// 补齐，而不是整份文件解析失败退回默认——后者会把用户已经调好的样式悄悄清掉。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DanmakuStyle {
    /// 字号（CSS px，Erika 默认 30）
    pub font_size: f64,
    /// 整体透明度（0.1-1.0，1.0 = 不透明）
    pub opacity: f64,
    /// 描边宽度（0-4，默认 1.0）
    pub outline_width: f64,
    /// 阴影样式：0=无 1=柔和 2=中等 3=强（默认 3=Strong）
    pub shadow: i32,
    /// 弹幕屏蔽规则（一行一条）。语法见 Erika `danmaku::rules`：
    ///
    /// - 纯文本 → 关键词子串；`ci:文本` → ASCII 大小写不敏感关键词
    /// - `re:表达式` 或既有的 `名称/表达式/` → 正则
    /// - `<标识>` → 屏蔽用户（匹配 B 站 XML 的 `user_hash`）；`[用户名]` → 屏蔽用户名
    /// - `type:top|bottom|scroll|reverse|special|code|bas|color|repeat` → 类型屏蔽
    /// - `len:>N` / `time:60-120` / `level:<2` → 长度 / 时间区间 / 用户等级
    ///
    /// 写错的规则**不会**让其它规则失效，但也不会生效——条数会显示在播放器诊断
    /// 浮窗的「弹幕」栏（见 `player.rs` 的 `屏蔽规则` 行）。
    pub block_words: Vec<String>,
}

impl Default for DanmakuStyle {
    fn default() -> Self {
        Self {
            font_size: 30.0,
            opacity: 1.0,
            outline_width: 1.0,
            shadow: 3,
            block_words: Vec::new(),
        }
    }
}

impl DanmakuStyle {
    /// 转成 Erika 弹幕布局配置：只覆盖用户可调字段，其余用 Erika 默认
    /// （滚动时长/轨道间距/布局开关等不动）。Erika `set_danmaku_config`
    /// 增量应用——相同配置 Unchanged 零开销，字号变化 Layout 重建，
    /// 透明/描边 PaintOnly 刷新。
    pub fn to_erika(&self) -> DanmakuLayoutConfig {
        DanmakuLayoutConfig {
            font_size: self.font_size as f32,
            opacity: self.opacity as f32,
            outline_width: self.outline_width as f32,
            shadow_style: DanmakuShadowStyle::from_code(self.shadow),
            // 屏蔽规则随布局配置一起下发：Erika 把 `block_words` 解释成规则集，
            // 配置变化即触发重新准备（`layout_equivalent` 会看到这个字段变了）。
            block_words: self.block_words.clone(),
            custom_font_family: preferred_font_family(),
            ..DanmakuLayoutConfig::default()
        }
    }

    /// 屏蔽规则摘要（诊断浮窗那行）：`3 条（关键词 1 · 正则 1 · 用户 1）`；
    /// 没有规则时返回 `未设置`——浮窗要能区分"没配"和"配了但没命中"。
    pub fn rule_summary(&self) -> String {
        rule_summary(&self.block_words)
    }
}

/// 规则分类摘要：按前缀把规则文本归到可见的几类里。
///
/// 这里**只做前缀分类**（不解析正则/数值），因为它的用途是"让用户看见自己配了
/// 什么"；真正能否编译由 Erika 的规则引擎判定，失败的条数另行显示（诊断浮窗的
/// 「规则错误」行）。分类口径与 Erika `danmaku::rules` 的文档表格一致。
pub fn rule_summary(words: &[String]) -> String {
    if words.is_empty() {
        return "未设置".to_string();
    }
    let (mut keyword, mut regex, mut user, mut name, mut typed, mut numeric) = (0, 0, 0, 0, 0, 0);
    for word in words {
        let trimmed = word.trim();
        let lower = trimmed.to_ascii_lowercase();
        if trimmed.is_empty() {
            continue;
        } else if lower.starts_with("re:") || legacy_regex_rule(trimmed) {
            regex += 1;
        } else if lower.starts_with("type:") {
            typed += 1;
        } else if lower.starts_with("len:")
            || lower.starts_with("time:")
            || lower.starts_with("level:")
        {
            numeric += 1;
        } else if trimmed.starts_with('<') && trimmed.ends_with('>') {
            user += 1;
        } else if trimmed.starts_with('[') && trimmed.ends_with(']') {
            name += 1;
        } else {
            keyword += 1;
        }
    }
    let mut parts: Vec<String> = Vec::new();
    let mut push = |label: &str, value: i32| {
        if value > 0 {
            parts.push(format!("{label} {value}"));
        }
    };
    push("关键词", keyword);
    push("正则", regex);
    push("用户", user);
    push("用户名", name);
    push("类型/数值", typed + numeric);
    format!("{} 条（{}）", words.len(), parts.join(" · "))
}

/// 兼容 Erika 既有的 `名称/表达式/` 正则写法（判据与内核保持一致）。
fn legacy_regex_rule(text: &str) -> bool {
    let Some(first) = text.find('/') else {
        return false;
    };
    let Some(last) = text.rfind('/') else {
        return false;
    };
    first != last && last == text.len() - 1 && last > first + 1
}

fn config_path() -> PathBuf {
    data_dir().join("danmaku_style.json")
}

/// 面板 UI 的可调域（与 `player.rs` 的 `style_slider_row` 调用点一一对应）。
///
/// 必须在 `load` 里就夹住：`Slider` 的 `value`/`minimum`/`maximum` 都是**受控
/// 属性**，声明越界值会被原生控件 clamp → "原生值 ≠ 声明值"永远成立 → 每帧
/// 重新下发 → `SetValue → clamp → ValueChanged → observation → 重渲染` 的
/// **高频自激循环**（滑块拖不动 + 面板闪烁 + UI 线程持续繁忙）。
pub const FONT_SIZE_RANGE: (f64, f64) = (12.0, 60.0);
/// 透明度域（面板 0.1~1.0）
pub const OPACITY_RANGE: (f64, f64) = (0.1, 1.0);
/// 描边宽度域（面板 0.0~4.0）
pub const OUTLINE_WIDTH_RANGE: (f64, f64) = (0.0, 4.0);
/// 阴影档位域（0=无 1=柔和 2=中等 3=强）
pub const SHADOW_RANGE: (i32, i32) = (0, 3);
/// 屏蔽规则条数上限。DanmakuFactory 的黑名单文件上限是 4096 行
/// （`src/main.c:696-720`）；这里取同一个量级，但真正常用的规则是个位数到几十条。
/// 超出的规则被丢弃而不是报错——界面显示的是实际生效的条数（设置页的规则编辑框
/// 在「应用」后会回填规范化结果，被截掉的行当场可见）。
pub const RULE_MAX: usize = 4096;

/// `danmaku_style.json` 的**读缓存**（样式本体，非规则表）。
///
/// 存在的理由：`load()` 的两个调用点都在**渲染路径**上——设置页每次渲染要
/// 读一次（`settings.rs` 的规则摘要），根组件每次渲染要读一次（`app.rs` 传
/// 给设置页的 `load_merge()` 同款）。每一次都是 `read_to_string` + JSON 解析 +
/// `clamp_to_ui_range()`（后者还会建 `HashSet` 并对每条规则 `trim().to_string()`）。
/// 而设置页任何一次重渲染（拖字号滑块每秒几十次、改任意设置项、`Tick`、resize）
/// 都在 UI 线程上重复做这件事。
///
/// **失效靠写者**：本进程内这份文件只由 [`save`] 写（`save_with_ui_appearance`
/// 与 `save_block_words` 都经它），写成功即更新缓存。因此"磁盘真值"与
/// "缓存值"始终一致 —— 唯一能让两者分叉的是**用户或别的程序在进程运行时手改
/// 这个文件**，而它是 `%LOCALAPPDATA%` 下的应用私有配置，不属于支持的操作。
///
/// 之所以不给规则表（`block_words`）也做缓存：`save_block_words` 与
/// `save_with_ui_appearance` 是**两个各自只管一组字段**的写者（见该函数注释），
/// 缓存必须覆盖合并后的整体，写者一多就容易漏更新；而规则表的规模有个位数到
/// 几十条，解析成本远低于样式本体。样式本体这边是单一写者，可以安全缓存。
static STYLE_CACHE: OnceLock<Mutex<Option<DanmakuStyle>>> = OnceLock::new();

/// 读取已保存弹幕样式（文件缺失/损坏回退默认值）。
///
/// **读出来就夹进 UI 域**（理由见上面各 RANGE 常量）：否则文件里的越界值会让
/// 样式面板的 Slider 陷入"声明 → 被 clamp → 再声明"的高频循环。
///
/// 命中 [`STYLE_CACHE`] 时零磁盘 IO（见那里的失效约定）。
pub fn load() -> DanmakuStyle {
    let cache = STYLE_CACHE.get_or_init(|| Mutex::new(None));
    if let Some(hit) = cache.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        return hit.clone();
    }
    let style = read_style_from_disk();
    *cache.lock().unwrap_or_else(|p| p.into_inner()) = Some(style.clone());
    style
}

/// [`load`] 的未缓存实现（真正的读盘 + 解析 + 夹取）。
fn read_style_from_disk() -> DanmakuStyle {
    let mut style: DanmakuStyle = read_to_string(config_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    style.clamp_to_ui_range();
    style
}

impl DanmakuStyle {
    /// 把可调字段夹进 UI 域（`load` 与 `save` 都调用：读写两侧都不会再传播
    /// 越界值）。
    pub fn clamp_to_ui_range(&mut self) {
        self.font_size = self.font_size.clamp(FONT_SIZE_RANGE.0, FONT_SIZE_RANGE.1);
        self.opacity = self.opacity.clamp(OPACITY_RANGE.0, OPACITY_RANGE.1);
        self.outline_width = self
            .outline_width
            .clamp(OUTLINE_WIDTH_RANGE.0, OUTLINE_WIDTH_RANGE.1);
        self.shadow = self.shadow.clamp(SHADOW_RANGE.0, SHADOW_RANGE.1);
        // 规则表：去掉空白项、去掉重复项、限条数。前两项是**正确性**（空规则在
        // 内核里会被报成 `RuleError::Empty`，重复项只会白白多编译一次），第三项
        // 是资源保护——每条正则都要编译成自动机，无上限的表会把准备阶段拖长。
        let mut seen = HashSet::new();
        self.block_words = self
            .block_words
            .iter()
            .map(|rule| rule.trim().to_string())
            .filter(|rule| !rule.is_empty())
            .filter(|rule| seen.insert(rule.clone()))
            .take(RULE_MAX)
            .collect();
    }

    /// 把 `ui` 提交的**外观字段**（字号/透明度/描边/阴影）盖到 `base` 上，
    /// `base` 的 `block_words` 原样保留。
    ///
    /// 存在的理由：`danmaku_style.json` 有两个写者，各管一组字段——
    /// 播放窗口的弹幕面板管外观（`ui`），设置页的「屏蔽规则」编辑框管规则
    /// （`base`，那份来自磁盘）。任一方拿自己的内存快照整份落盘，都会把对方刚写
    /// 的字段回滚。先把两组字段合成一份再写，是唯一不丢数据的做法。
    ///
    /// 用 `..ui` 而不是逐字段重新列举：将来 `DanmakuStyle` 新增字段时默认归
    /// "外观侧"（跟随 `ui`），不会静默漏字段——与 Erika `without_paint_only_fields`
    /// 的取舍同一理由（漏字段的代价是设置项无声失效）。
    pub fn merged_with_ui_appearance(&self, ui: &Self) -> Self {
        Self {
            block_words: self.block_words.clone(),
            ..ui.clone()
        }
    }
}

// ===================== 弹幕合并（刷屏去重）设置 =====================
//
// 引擎是 `core::danmaku_merge`（pakku.js 思路的 Rust 实现）。这里只管
// **总开关 + 引擎参数**，全部一一映射到 `MergeParams`；默认值就用
// `MergeParams::default()`——那套默认照搬 pakku 原版（放大门槛 5 / 对数底 5，
// `post_combine.ts:13-15`），不在本层另立一套。
//
// 为什么默认**开启**：这是引擎文档里描述的默认行为（pakku 与 PiliNara 侧同样
// 默认开），而且用户在此之前"看不到任何效果"正是因为整条链路从未接线。关闭
// 开关即完全回到逐条喂入（`window/player.rs` 里合并不存在时的老路径）。

/// 弹幕合并设置（bili-rs 层模型，独立于 `MergeParams` 便于 JSON 持久化）。
///
/// `#[serde(default)]`：旧文件缺字段（或将来加字段）时按默认值补齐，而不是
/// 整个文件解析失败退回默认——后者会把用户已经调好的参数悄悄清掉。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DanmakuMergeSettings {
    /// 总开关。关闭 = 弹幕逐条喂给内核（与接线前完全一致）
    pub enabled: bool,
    /// 时间窗（毫秒）：多久之内的相似弹幕算同一波
    pub window_ms: i64,
    /// 字符距离上限（0/3/5/8 是 PiliNara 设置页的预设）
    pub max_distance: i32,
    /// 2-gram 余弦阈值（**≤ 它算相似**；>100 等于关掉这一级）
    pub max_cosine: i32,
    /// 拼音（谐音）级：把文本转成音节序列再比一次（"耗子尾汁"↔"好自为之"）
    pub use_pinyin: bool,
    /// 合并后是否放大字号（条数越多放得越大）
    pub enlarge: bool,
    /// 放大门槛：簇内条数**严格大于**它才开始放大（默认 5，照 pakku）
    pub enlarge_threshold: u32,
    /// 条数标记形式：`"subscript"`（默认，`₍₅₎文本`）/ `"bracketed"`（`[x5]文本`）
    ///
    /// 存字符串而不是枚举：本层要 JSON 往返，而枚举在 `core` 侧（`CountMarkStyle`）；
    /// 存字符串也让配置文件人眼可读（与 pakku 的 `DANMU_SUBSCRIPT` 开关同义）。
    /// 非法值在 [`DanmakuMergeSettings::clamp_to_ui_range`] 里夹回默认。
    pub mark_style: String,
    /// 条数标记位置：`"prefix"`（默认）/ `"suffix"` / `"off"`（对应 pakku
    /// `DANMU_MARK` 的 `'prefix'` / `'suffix'` / `'off'`）
    pub mark_position: String,
}

impl Default for DanmakuMergeSettings {
    fn default() -> Self {
        let p = MergeParams::default();
        Self {
            enabled: true,
            window_ms: p.window_ms,
            max_distance: p.max_distance,
            max_cosine: p.max_cosine,
            use_pinyin: p.use_pinyin,
            enlarge: p.enlarge,
            enlarge_threshold: p.enlarge_threshold,
            mark_style: "subscript".to_string(),
            mark_position: "prefix".to_string(),
        }
    }
}

/// 条数标记形式（设置页下拉）的合法取值。
pub const MERGE_MARK_STYLES: &[&str] = &["subscript", "bracketed"];
/// 条数标记位置（设置页下拉）的合法取值。
pub const MERGE_MARK_POSITIONS: &[&str] = &["prefix", "suffix", "off"];

impl DanmakuMergeSettings {
    /// 转成引擎参数（其余字段——代表位置/分桶/跳过清单/条数标记门槛/对数底/
    /// 模式提升——沿用引擎默认，本层不暴露）。
    pub fn to_params(&self) -> MergeParams {
        use crate::core::danmaku_merge::{CountMarkPosition, CountMarkStyle};
        MergeParams {
            window_ms: self.window_ms,
            max_distance: self.max_distance,
            max_cosine: self.max_cosine,
            use_pinyin: self.use_pinyin,
            enlarge: self.enlarge,
            enlarge_threshold: self.enlarge_threshold,
            mark_style: if self.mark_style == "bracketed" {
                CountMarkStyle::Bracketed
            } else {
                CountMarkStyle::Subscript
            },
            mark_position: match self.mark_position.as_str() {
                "suffix" => CountMarkPosition::Suffix,
                "off" => CountMarkPosition::Off,
                _ => CountMarkPosition::Prefix,
            },
            ..Default::default()
        }
    }

    /// 把可调字段夹进 UI 域（口径同 `DanmakuStyle::clamp_to_ui_range`：读与写
    /// 两侧都夹，越界值不会在文件与控件之间来回传播）。
    ///
    /// 两个字符串字段夹的是**枚举合法性**：文件里写了 `"mark_style":"xxx"` 时
    /// 落回默认值，而不是让设置页的下拉找不到匹配项（`combo_row` 的
    /// `position(...)` 会 `unwrap_or(0)`，但保存回去的仍可能是非法值）。
    pub fn clamp_to_ui_range(&mut self) {
        self.window_ms = self.window_ms.clamp(MERGE_WINDOW_RANGE.0, MERGE_WINDOW_RANGE.1);
        self.max_distance = self
            .max_distance
            .clamp(MERGE_DISTANCE_RANGE.0, MERGE_DISTANCE_RANGE.1);
        self.max_cosine = self
            .max_cosine
            .clamp(MERGE_COSINE_RANGE.0, MERGE_COSINE_RANGE.1);
        self.enlarge_threshold = self
            .enlarge_threshold
            .clamp(MERGE_THRESHOLD_RANGE.0, MERGE_THRESHOLD_RANGE.1);
        if !MERGE_MARK_STYLES.contains(&self.mark_style.as_str()) {
            self.mark_style = "subscript".to_string();
        }
        if !MERGE_MARK_POSITIONS.contains(&self.mark_position.as_str()) {
            self.mark_position = "prefix".to_string();
        }
    }

    /// 参数摘要（诊断浮窗那行 + 合并日志共用）。
    ///
    /// 关掉合并时返回"未启用"——不然浮窗会显示一组根本没参与计算的数字。
    /// 注意这不只是措辞：`api::video::danmaku_build` 在未启用时**根本不构造
    /// `MergeParams`**（走逐条透传分支），所以摘要是唯一能说明"本次没算"的东西。
    pub fn describe(&self) -> String {
        if !self.enabled {
            return "未启用".to_string();
        }
        describe_params(&self.to_params())
    }
}

/// 引擎参数的摘要文本（**只列真正影响判定的项**）；`max_cosine > 100` 按
/// 引擎语义显示为"关"（那一级判定关闭，展示 101 只会让人以为"阈值很大"）。
pub fn describe_params(p: &MergeParams) -> String {
    format!(
        "窗口 {}s · 字距 {} · 余弦 {} · 谐音{} · 放大{}{}",
        p.window_ms / 1000,
        p.max_distance,
        if p.max_cosine > 100 {
            "关".to_string()
        } else {
            p.max_cosine.to_string()
        },
        if p.use_pinyin { "开" } else { "关" },
        if p.enlarge { "开" } else { "关" },
        // 只有真的会放大时才列门槛（关掉放大还显示"8 条起"是误导）
        if p.enlarge {
            format!("（{} 条起）", p.enlarge_threshold + 1)
        } else {
            String::new()
        }
    )
}

/// 时间窗域（毫秒）：5~40s，与 PiliNara 设置页一致。
pub const MERGE_WINDOW_RANGE: (i64, i64) = (5_000, 40_000);
/// 字符距离域（0 = 只合并归一化后完全相同的）
pub const MERGE_DISTANCE_RANGE: (i32, i32) = (0, 8);
/// 余弦阈值域（101 = 关闭该级判定；其余为 30/45/60）
pub const MERGE_COSINE_RANGE: (i32, i32) = (30, 101);
/// 放大门槛域（PiliNara 设置页滑杆范围 2~20，见
/// `setting/pages/danmaku_merge_setting.dart:242-247`）
pub const MERGE_THRESHOLD_RANGE: (u32, u32) = (2, 20);

/// 放大门槛预设（值与文案）。
///
/// **文案必须是"严格大于"的表述**：引擎判据是 `count > threshold`
/// （`danmaku_merge` 里 `count <= threshold → 1.0`），所以门槛 5 的含义是
/// "**6 条起**才放大"。写"5 条以上"会被读成"5 条就放大"，而且同一屏的
/// `describe_params` 显示的是"6 条起"——两套说法并排出现，用户只会以为其中
/// 一个写错了。文案里的倍率按 pakku 的默认（对数底 5）算：
/// 6 条 ≈ 1.11×、10 条 ≈ 1.43×、20 条 ≈ 1.86×、100 条 ≈ 2.86×。
pub const MERGE_THRESHOLD_OPTIONS: &[(u32, &str)] = &[
    (3, "4 条起（更明显）"),
    (5, "6 条起（默认，pakku 原版）"),
    (7, "8 条起（PiliNara 的默认）"),
    (10, "11 条起"),
    (20, "21 条起（只放大刷屏）"),
];

/// 时间窗预设（秒 → 显示文案）。
pub const MERGE_WINDOW_OPTIONS: &[(i64, &str)] = &[
    (5_000, "5 秒"),
    (10_000, "10 秒"),
    (15_000, "15 秒"),
    (20_000, "20 秒（默认）"),
    (25_000, "25 秒"),
    (30_000, "30 秒"),
    (35_000, "35 秒"),
    (40_000, "40 秒"),
];

/// 字符距离预设（值与文案）。文案给的是**用户感受**，不是公式。
pub const MERGE_DISTANCE_OPTIONS: &[(i32, &str)] = &[
    (0, "0 · 只合并完全相同的"),
    (3, "3 · 谨慎"),
    (5, "5 · 默认"),
    (8, "8 · 激进（相近的句子也合并）"),
];

/// 余弦阈值预设（值与文案）。101 = 不按相似度合并（只靠字面）。
pub const MERGE_COSINE_OPTIONS: &[(i32, &str)] = &[
    (101, "不计相似度（只按字面）"),
    (60, "60 · 谨慎"),
    (45, "45 · 默认"),
    (30, "30 · 激进（不太像的也算重复）"),
];

fn merge_config_path() -> PathBuf {
    data_dir().join("danmaku_merge.json")
}

/// 进程内的合并设置版本号：`save_merge` 每次写入都 +1。
///
/// 用途只有一个——**让改设置立刻作用到正在播放的视频**：播放窗口的 500ms
/// 轮询比对版本号，发现变化就用内存里的原始弹幕重新合并一次（不需要重新
/// 联网）。设置页与播放窗口在同一个进程里，所以进程内计数器足够；重启后
/// 归零也无害（重启本来就要重新读文件）。
static MERGE_REV: AtomicU64 = AtomicU64::new(0);

/// 当前合并设置版本号（见 [`MERGE_REV`]）。
pub fn merge_rev() -> u64 {
    MERGE_REV.load(Ordering::Relaxed)
}

/// `danmaku_merge.json` 的**读缓存**（失效约定同 [`STYLE_CACHE`]，理由也同：
/// `load_merge()` 的调用方在**渲染路径**上——设置页每次渲染传一次给
/// `settings_ui`，而设置页的重渲染非常频繁（拖滑块、切换 Tab、`Tick`、resize）。
/// 每次都是读盘 + JSON 解析 + `clamp_to_ui_range`。
///
/// 本文件在进程内**只由 [`save_merge`] 写**，所以"写者更新缓存"就足以保持
/// 与磁盘一致。
static MERGE_CACHE: OnceLock<Mutex<Option<DanmakuMergeSettings>>> = OnceLock::new();

/// 读取已保存的合并设置（文件缺失/损坏回退默认值）。
///
/// 命中 [`MERGE_CACHE`] 时零磁盘 IO。
pub fn load_merge() -> DanmakuMergeSettings {
    let cache = MERGE_CACHE.get_or_init(|| Mutex::new(None));
    if let Some(hit) = cache.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        return hit.clone();
    }
    let s = read_merge_from_disk();
    *cache.lock().unwrap_or_else(|p| p.into_inner()) = Some(s.clone());
    s
}

/// [`load_merge`] 的未缓存实现。
fn read_merge_from_disk() -> DanmakuMergeSettings {
    let mut s: DanmakuMergeSettings = read_to_string(merge_config_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    s.clamp_to_ui_range();
    s
}

/// 保存合并设置（改动时调用）并让版本号前进（正在播放的视频据此重新合并）。
pub fn save_merge(settings: &DanmakuMergeSettings) {
    let mut s = settings.clone();
    s.clamp_to_ui_range();
    // 读缓存与磁盘同步更新（内存先行，与 STYLE_CACHE 同一取舍：写盘失败不该
    // 让用户刚改的合并设置在 UI 上弹回去）。
    *MERGE_CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some(s.clone());
    if let Ok(json) = serde_json::to_string_pretty(&s) {
        let path = merge_config_path();
        let _ = create_dir_all(path.parent().unwrap());
        if let Err(e) = write(&path, json) {
            diag(format!("[danmaku_merge] 保存失败: {e}"));
        }
    }
    MERGE_REV.fetch_add(1, Ordering::Relaxed);
}

/// 规则列表 → 编辑框的多行文本（设置页首次渲染时用来回填输入框）。
///
/// 与 [`block_words_from_text`] 严格互逆的一对：`from_text(to_text(w)) == w`
/// 对任何已过 [`DanmakuStyle::clamp_to_ui_range`] 的 `w` 成立（那一步已经去过
/// 空行与重复项），这也是设置页「不要把自己显示的东西再改一遍」的前提。
pub fn block_words_to_text(words: &[String]) -> String {
    words.join("\n")
}

/// 编辑框的多行文本 → 规则列表（**一行一条**）。
///
/// 口径与 [`DanmakuStyle::clamp_to_ui_range`] 完全一致，且刻意放在同一个文件
/// 里挨着：两处判据一旦不一致，设置页就会"显示一套、生效另一套"。
///
/// - 按 `\n` 拆行（`\r` 由 `trim` 吃掉：粘贴进来的文本可能是 CRLF）；
/// - 每行 `trim()`；
/// - 丢掉空行（`RuleError::Empty` 在内核里是一条"未生效"，不该占一个位）；
/// - 去掉重复项、限制 `RULE_MAX` 条，且**保持用户书写的顺序**；
/// - 行内的空格**保留**（`ci: 文本` 这类写法里空格是规则的一部分，不在这里改）。
pub fn block_words_from_text(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    text.lines()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .filter(|line| seen.insert(line.to_string()))
        .take(RULE_MAX)
        .map(|line| line.to_string())
        .collect()
}

/// 进程内的**屏蔽规则**版本号：`save_block_words` 每次写入都 +1。
///
/// 存在的理由与 [`MERGE_REV`] 完全相同：设置页改规则必须能作用到**正在播放**
/// 的视频。消费者是播放窗口的 500ms 轮询——`player.rs::poll_tick` 比对
/// [`block_words_rev`] 后调 `apply_danmaku_rules_from_disk`，由它 `load()` 重读
/// 磁盘并刷新播放窗口的全部样式读点（`danmaku_style_ref` 给内核、`danmaku_style`
/// 给诊断浮窗那行），再下发给内核重跑一次过滤。
///
/// 规则属于 `DanmakuStyle`，而播放窗口只在弹幕面板被调节时才写
/// `danmaku_style_ref`、没有任何一处重读磁盘——所以这条版本号是设置页 → 播放窗口
/// 的唯一通道，删掉它就等于把"改完规则立刻生效"重新变回"重开视频才生效"。
static RULE_REV: AtomicU64 = AtomicU64::new(0);

/// 当前屏蔽规则版本号（见 [`RULE_REV`]）。消费者见那里的说明。
pub fn block_words_rev() -> u64 {
    RULE_REV.load(Ordering::Relaxed)
}

/// 保存**仅屏蔽规则**（设置页的规则编辑框点击「应用」时调用）。
///
/// 为什么不是「设置页读一份 `DanmakuStyle`、改 `block_words`、`save()` 整份写回」：
/// 样式与规则是两个入口（字号/透明度/描边/阴影在播放器面板里调），拿一份可能
/// 已经过时的样式整份覆盖，会把用户刚在面板里调好的外观悄悄改回去。这里**先从
/// 磁盘读当前的样式**、只替换 `block_words` 再落盘 —— 读-改-写让两个入口互不
/// 覆盖对方的字段（面板与设置页在别的字段上的竞争见交付报告里记的残余风险）。
///
/// ⚠️ 调用方必须已经过 [`DanmakuStyle::clamp_to_ui_range`] 的同一套口径（空行/
/// 重复项/条数上限）；`save` 本身会再夹一次，所以传原始列表也安全。
pub fn save_block_words(words: Vec<String>) {
    let mut style = load();
    style.block_words = words;
    save(&style);
    RULE_REV.fetch_add(1, Ordering::Relaxed);
}

/// 保存**仅外观字段**（播放窗口的弹幕面板调节字号/透明度/描边/阴影时调用）。
///
/// 与 [`save_block_words`] 严格对称的一对读-改-写：前者管规则、保留外观，后者管
/// 外观、保留规则。两个入口（设置页的规则编辑框、播放器面板的滑块）写的是同一份
/// `danmaku_style.json`，任一方拿自己的内存快照整份 `save()` 都会把对方刚改的字
/// 段回滚——那正是"设置页点了应用却没生效"的根因。
///
/// 返回**实际落盘的那一份**：调用方要用它刷新内存读点（`danmaku_style_ref` /
/// `danmaku_style`），不能再用自己传进来的 `ui`（里面没有磁盘上的规则）。
pub fn save_with_ui_appearance(ui: &DanmakuStyle) -> DanmakuStyle {
    let mut merged = load().merged_with_ui_appearance(ui);
    merged.clamp_to_ui_range();
    save(&merged);
    merged
}

/// 保存弹幕样式（调节时调用）。
pub fn save(style: &DanmakuStyle) {
    // 落盘前也夹一次（同 subtitle 侧的理由）
    let mut style = style.clone();
    style.clamp_to_ui_range();
    // **先更新读缓存再落盘**：落盘失败时内存仍是用户刚设的值（与 `save_merge`
    // 的"内存先行"策略一致：写盘失败不该让用户刚调好的样式在 UI 上弹回去）。
    // 顺序反过来会出现"落盘失败 → 缓存仍持旧值 → 面板显示回退"的假象。
    *STYLE_CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some(style.clone());
    if let Ok(json) = serde_json::to_string_pretty(&style) {
        let path = config_path();
        let _ = create_dir_all(path.parent().unwrap());
        if let Err(e) = write(&path, json) {
            diag(format!("[danmaku_style] 保存失败: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::DanmakuStyle;

    /// 两个写者各管一组字段时的合并口径：**外观取 `ui`、规则取 `base`**。
    ///
    /// 这条判据是"设置页点了应用却没生效"的根因所在——播放器面板调字号时如果整份
    /// 落盘，磁盘上刚写好的屏蔽规则会被内存快照回滚。这里把口径钉成可测的纯函数。
    #[test]
    fn ui_appearance_merge_keeps_disk_rules() {
        let disk = DanmakuStyle {
            font_size: 40.0,
            opacity: 0.5,
            outline_width: 2.0,
            shadow: 1,
            block_words: vec!["广告".to_string(), "type:repeat".to_string()],
        };
        let ui = DanmakuStyle {
            font_size: 22.0,
            block_words: vec!["面板里不该出现的旧规则".to_string()],
            ..disk.clone()
        };

        let merged = disk.merged_with_ui_appearance(&ui);
        assert_eq!(merged.font_size, 22.0, "外观字段要跟随面板（ui）");
        assert_eq!(
            merged.block_words, disk.block_words,
            "规则必须保持磁盘那份，不能被面板的内存快照覆盖",
        );
        // 面板没动的其余外观字段不受影响
        assert_eq!(merged.opacity, disk.opacity);
        assert_eq!(merged.outline_width, disk.outline_width);
        assert_eq!(merged.shadow, disk.shadow);
    }
}
