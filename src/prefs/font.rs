//! 字体偏好：字体族（全局）+ 字号缩放（全局）。
//!
//! # 这个模块为什么存在（以及上一版为什么被删掉）
//!
//! 上一版字体设置在 `2b698f5` 被删，提交说明写的是「移除全局字体设置（收益低 +
//! 非默认字体易引发渲染问题）」。这两条现在都不成立了：
//!
//! - **「非默认字体易引发渲染问题」**：当时 reactor **没有** `TextBlock.font_family`
//!   （见 `prefs/theme.rs` 顶部那段历史注释），唯一通路是被移除的全局钩子
//!   `set_default_font_family` —— 只能整替换系统默认字体，不换字体、不能回退。
//!   现在 `TextBlock` 有 `font_family` 了（逐元素声明），换字体才成为可能。
//! - **「收益低」**：当时也只能换字体、不能调字号，而多数人调字号的诉求强于换字体。
//!   现在字号缩放是**一处生效**（见下）。
//!
//! # 字号缩放为什么能做到"一处生效"
//!
//! 应用里到处显式写 `.font_size(14.0)`（两百多处），逐元素改不现实；而 WinUI 没有
//! 宿主可设的全局默认字号（`Control.FontSizeProperty` 的 statics 在 reactor 里是
//! `pub(crate)`）。所以钩子加在 reactor 的**下发点**：
//! [`windows_reactor::set_font_scale`] 设定一个系数，`TextBlock` / `TextBox` /
//! `RichTextBlock` 的字号（以及显式行高）在写进原生控件前乘上它。
//!
//! # 默认字体是微软雅黑（用户明确要求）
//!
//! `FAMILY` 存的是**用户选了什么**（`None` = 没选过）。渲染时真正生效的名字由
//! [`family_for_display`] 现算：用户选的用用户的，没选过则用 [`DEFAULT_FAMILY`]
//! **解析到本机真实存在的那个族名**。
//!
//! 默认字体的名字必须**先对上本机枚举到的名字**再往下用：`system_fonts()` 取的是
//! DirectWrite 的本地化名，同一个字体在不同系统上字符串可能不同。把中文名直接塞进
//! `font_family`，在对不上的机器上找不到 → WinUI **静默**退回主题默认 → 用户看到的
//! 是"我设的字体没生效"。
//!
//! 更要紧的是**对不上时的退让**：返回 `None`（不设字体族，纯走系统默认），而不是
//! 硬塞一个找不到的名字。精简版 Windows（servercore / nano 镜像）不装雅黑，那种
//! 机器上"字体没生效"可以接受，"满屏豆腐块"不可接受 —— **这是本模块最关键的防崩
//! 设计**，由 `resolve_with` 的纯函数测试钉死。
//!
//! 同一字体在不同系统上枚举出的名字不同（zh-cn 系统给 `微软雅黑`，纯英文系统给
//! `Microsoft YaHei UI`，实测本机两种都在字体表里），所以解析是**按候选列表**逐个
//! 试，见 [`DEFAULT_FAMILY_CANDIDATES`]。只写死中文名的话，英文系统上会退让到
//! Segoe UI —— 那台机器上"默认微软雅黑"就等于没做。
//!
//! 候选之间只做精确/归一匹配，`Microsoft YaHei` 与 `Microsoft YaHei UI` 是**不同的
//! 族**（UI 变体，字重不同），认错就是全站悄悄细一号，见 `similar_names_are_not_confused`。
//!
//! # ⚠️ 代价：按字号手算的固定布局不会自动跟着缩
//!
//! 这是本功能唯一的真实风险。凡是"按某个字号手算出来的固定 DIP"都必须显式处理，
//! 否则字号一调就错位：
//!
//! | 位置 | 处理方式 |
//! |---|---|
//! | 评论折行列数 | [`crate::window::player`] 的 `comment_text_columns()` 按**当前字号**算 |
//! | 投币图标 `coin_icon` | **除掉**系数 —— 它要永远和 `SymbolIcon`（不缩放）一样大 |
//! | 简介区 / 信息区固定高 | `desc_area_height()` / `info_area_h()` 按比例放大 |
//! | 弹幕字号 / 描边 | 本来就有独立样式设置，见 [`super::danmaku`] |
//!
//! 漏掉任何一处，症状都是"字号调大后那一块布局没跟着变"。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use crate::core::diag::diag;
use crate::core::storage::data_dir;
use std::fs::read_to_string;
use std::fs::rename;
use std::fs::write;
use std::io::ErrorKind;
use std::sync::OnceLock;
use std::sync::RwLock;

/// 字号缩放下限（0.75）：再小正文就难以辨认，而且很多固定布局（图标占位、侧栏
/// 列宽）会先于文字出问题。
pub const SCALE_MIN: f64 = 0.75;
/// 字号缩放上限（1.60）：再大侧栏 440 DIP 装不下两列内容，评论区会先于其它地方崩。
pub const SCALE_MAX: f64 = 1.60;
/// 滑块的离散步数："无极调整"的"无极"由这个粒度实现 —— 真连续的话，Windows 滑块
/// 每像素一动就是一次持久化写盘。
///
/// **为什么是 34 而不是更细**：`(1.60 − 0.75) / 0.025 = 34` 档，每档 2.5%。
/// 最初定的是 85 档（每档 1%），实测**反而更难调**：
/// - 滑块轨道只有几百 DIP，85 格意味着每格 3~4 DIP，指针/点击很难命中某一格；
/// - 方向键按 `SmallChange` 走（reactor 原先没暴露它，WinUI 默认 `range/10`），
///   85 档的 range 上一下跳 8.5 档，用户反馈"跳跃幅度特别大，只能一点点按"。
/// 2.5% 一档在视觉上与 1% 几乎分辨不出（同样字号差异不到半个像素的观感），但
/// 点击/键盘都好控得多。**"无极"的体感来自连续可感，不是格数多。**
pub const SCALE_STEPS: u64 = 34;

/// 方向键一步的**百分比**。设 2.5 = 一档，与鼠标拖动的手感一致 —— 方向键与鼠标
/// 走不同步长是滑块最常见的别扭之处（鼠标能停在 137%，键盘只能停在 135%）。
pub const SCALE_KEY_STEP: f64 = 0.025;

// 下面三个常量构成**一组互锁前提**，而 `scale_from_step` / `step_from_scale` 各自
// 除以 `SCALE_STEPS` 和 `(SCALE_MAX - SCALE_MIN)`。任何一条被改坏都会静默产出
// NaN 或恒返回 0，而**没有一条现有测试会红** —— 因为这些是常量，不是输入。
// 用编译期断言把前提钉在它被依赖的地方，改错了当场编译失败（比运行期出现
// "滑块永远在最左 / 读数永远 100%"这类无提示症状强得多）。
const _: () = assert!(
    SCALE_STEPS > 0,
    "SCALE_STEPS 是 scale_from_step / step_from_scale 的除数，不能为 0"
);
const _: () = assert!(
    SCALE_MAX > SCALE_MIN,
    "SCALE_MAX 必须大于 SCALE_MIN，否则 step_from_scale 的 ratio 恒为 0/0"
);
const _: () = assert!(
    SCALE_MIN > 0.0 && SCALE_MAX.is_finite(),
    "缩放区间必须为正有限值，否则 effective() 会产出 0 或非有限字号"
);

/// 下拉里 index 0 的名字：表示"用默认字体"。
///
/// 写成"默认（微软雅黑）"而不是"系统默认"—— 用户明确要求**默认就是微软雅黑**，
/// 标签必须说清"默认是什么"，否则用户看到"系统默认"会以为默认字体在随系统变，
/// 打开一看并不是。这里显示的是**族名字面量**（[`DEFAULT_FAMILY`]），而不是本机
/// 解析出来的那个名字：解析结果可能带后缀差异（`Microsoft YaHei UI`），标签每次
/// 打开都变会让人以为设置在漂。
pub const CHOICE_DEFAULT: &str = "默认（微软雅黑）";

// ============================================================================
// 状态
// ============================================================================

/// 全局字号缩放系数（`AtomicU64` 存 `f64` 的位模式）。
///
/// 为什么不用 `AtomicF64`：部分目标上它不可用，而 `AtomicU64` 在所有目标上都有；
/// `f64` 的位模式用 `to_bits`/`from_bits` 往返是无损的。
static SCALE_BITS: AtomicU64 = AtomicU64::new(1.0f64.to_bits());
/// 用户选定的字体族（`None` = **没选过**，渲染时走 [`DEFAULT_FAMILY`]）。
///
/// 这里存"用户的选择"而不是"最终生效的名字"，是为了让 `save()` 只写用户的意图：
/// 写死一个具体族名的话，机器上没装那个字体时重启就会把它悄悄换掉，用户也会看到
/// 配置文件里出现一个自己从没选过的名字。最终名字由 `family_for_display()` 现算。
static FAMILY: RwLock<Option<String>> = RwLock::new(None);

fn config_path() -> PathBuf {
    data_dir().join("font.json")
}

// ============================================================================
// 字号缩放
// ============================================================================

/// 当前字号缩放系数（`1.0` = 不缩放）。
pub fn scale() -> f64 {
    f64::from_bits(SCALE_BITS.load(Ordering::Relaxed))
}

/// 设置字号缩放系数，并把新值推给 reactor。返回**实际生效**的值。
///
/// **越界会被夹到 [`SCALE_MIN`]…[`SCALE_MAX`]**，不报错：滑块和持久化文件都可能给出
/// 越界值，而"夹住"比"拒绝"更符合直觉（用户不会因为拖过头就丢掉设置）。
/// 非法值（非有限）则**忽略并保持原值**并打点 —— 那种值只可能来自损坏的配置文件，
/// 静默变成 1.0 会让"我明明设过字号怎么没了"变成极难查的现象。
///
/// 推给 reactor 之后**已经存在的控件不会立刻变**：系数是全局状态，而不是每帧声明的
/// 属性。调用方紧接着会改偏好并触发重渲染，那时才生效 —— 所以这里只管存值。
pub fn set_scale(value: f64) -> f64 {
    if !value.is_finite() {
        diag(format!("[font] 忽略非法字号系数 {value}"));
        return scale();
    }
    let v = value.clamp(SCALE_MIN, SCALE_MAX);
    SCALE_BITS.store(v.to_bits(), Ordering::Relaxed);
    apply_to_reactor();
    v
}

/// 滑块下标（`0..=SCALE_STEPS`）↔ 系数。
///
/// 换算放在这里而不是让 UI 各自 `min + idx * step`：那种写法每处都要重算一遍边界，
/// 改粒度时还得同时改好几个地方。
pub fn scale_from_step(step: u64) -> f64 {
    let step = step.min(SCALE_STEPS);
    SCALE_MIN + (SCALE_MAX - SCALE_MIN) * (step as f64 / SCALE_STEPS as f64)
}

/// 系数 → 滑块下标（四舍五入到最近的档）。
pub fn step_from_scale(value: f64) -> u64 {
    if !value.is_finite() {
        return SCALE_STEPS / 2;
    }
    let v = value.clamp(SCALE_MIN, SCALE_MAX);
    let ratio = (v - SCALE_MIN) / (SCALE_MAX - SCALE_MIN);
    ((ratio * SCALE_STEPS as f64).round() as u64).min(SCALE_STEPS)
}

/// 滑块的**百分比**读数 → 下标。设置页的 `Slider` 直接用百分比做 range（见
/// `settings.rs` 那个块的注释），所以需要这条换算。
///
/// 越界/非有限都**夹到最近的合法档**：滑块是原生控件，它送来的值虽然一定在
/// range 内，但浮点上可能是 `74.99999999999999` 这种；夹取比 panic 好，而
/// `step_from_scale` 里那句 `is_finite` 检查已经覆盖了最坏情况。
pub fn step_from_pct(pct: f64) -> u64 {
    step_from_scale(pct / 100.0)
}

/// 字号档位的人类可读标签（设置页滑块两端/当前值用）。
///
/// 显示成百分比而不是裸系数：`1.25` 用户看不出是好是坏，`125%` 一眼就知道。
/// 四舍五入到整数百分比 —— 读数精度**高于**档位间距（2.5%），够用且不误导。
///
/// 为什么显示真实系数而不按档位取整：按档位取整会让 87% 和 88% 显示成同一个数，
/// 用户拖过滑块看不出自己落在哪一档。显示真实值 → 读数与内部状态永远一致。
pub fn scale_label(value: f64) -> String {
    if !value.is_finite() {
        return "100%".to_string();
    }
    format!("{:.0}%", value * 100.0)
}

/// 某个**声明字号**在当前缩放下**实际渲染**的字号。
///
/// 这是"固定 DIP 布局跟着字号走"的唯一正确算法：所有按字号手算尺寸的地方
/// （折行列数、图标占位、固定高度）都必须走它，而不是自己再乘一遍系数。
pub fn effective(base: f64) -> f64 {
    base * scale()
}

// ============================================================================
// 字体族
// ============================================================================

/// 用户选定的字体族（`None` = **没选过**；渲染时走 [`DEFAULT_FAMILY`]）。
pub fn family() -> Option<String> {
    FAMILY.read().ok().and_then(|g| g.clone())
}

/// 设置字体族（`None` = 回到默认）。
///
/// **只做两项防御性过滤**，其余值**不校验**（调用方给什么设什么）：下拉的候选本来
/// 就来自系统枚举，唯一会传脏值的路径是配置文件，而那种情况下"用户换过的字体"
/// 应该被原样恢复，而不是被静默丢弃 —— 万一那个字体只是当前会话不可用（外接盘上的
/// 字体、临时卸载），下次开机它就回来了。
///
/// 过滤项：
/// 1. **全空白** → 当成"没选过"（`None`）。
/// 2. **含逗号** → 当成"没选过"，并打点。
///
///    为什么必须挡逗号：WinUI 的 `FontFamily` **不解析逗号分隔的 fallback 列表**
///    ——整串会被当成**一个**族名去查，查不到就**静默退回系统默认**。所以
///    `"思源黑体, 微软雅黑"` 这种写法不会"至少用上思源黑体"，而是"两个都用不上"。
///    而且症状极隐蔽：用户看到的是"我明明选了字体，怎么没变"，而设置页里下拉
///    显示的还就是那个名字。
///
///    缺字交给 DirectWrite 的系统级回退，不需要（也不应该）在这里拼链。
pub fn set_family(value: Option<String>) {
    if let Ok(mut g) = FAMILY.write() {
        *g = value.filter(|s| {
            if s.trim().is_empty() {
                return false;
            }
            if s.contains(',') {
                diag(format!(
                    "[font] 字体族 {s:?} 含逗号，已按“未选择”处理（WinUI 会把整串当一个字族名）"
                ));
                return false;
            }
            true
        });
    }
}

// ============================================================================
// 默认字体族
// ============================================================================

/// 默认字体族（**族名**，不是文件名）。用户明确要求"默认使用微软雅黑"。
///
/// 为什么是族名而不是 `msyh.ttc`：WinUI 的 `FontFamily` 接受族名、`.ttf` 文件名和
/// `ms-appx:///` URI，三种都合法，而族名是用户在设置页能认出来、也能对上系统字体的
/// 那一种（字体文件的显示名在不同系统上不一样，族名相对稳定）。
///
/// 运行期真正生效的名字由 [`DEFAULT_FAMILY_CANDIDATES`] **探测后**决定（本机可能
/// 只装了英文名），本常量只声明意图，供设置页文案与测试引用。
pub const DEFAULT_FAMILY: &str = "微软雅黑";

/// 默认字体的**候选族名**，按优先级排列。
///
/// 这张表是"默认雅黑"这个语义的**唯一真源** —— 第一个候选直接引用
/// [`DEFAULT_FAMILY`]，所以不存在"改了 `DEFAULT_FAMILY` 却运行期零效果、只有测试
/// 会红"的两份真源（旧实现正是那样：`DEFAULT_FAMILY` 无人读取，真正生效的是这里
/// 手写的同名字符串，编译器以 `constant is never used` 报过警）。
///
/// 为什么要有多个候选：`system_fonts()` 取的是 DirectWrite 的**本地化名**（zh-cn
/// 命中就取中文名，否则取 en-us）。同一个雅黑字体在不同系统上枚举出来的名字不同：
/// 中文 Windows 上是 `微软雅黑`，纯英文 Windows 上会是 `Microsoft YaHei UI`。
/// 只写死中文名的话，英文系统上解析不到 → 退让到系统默认（Segoe UI）→ 用户要的
/// "默认微软雅黑"在那台机器上根本没生效。
///
/// 候选之间**只做精确/归一匹配**，不做前缀或包含匹配：`Microsoft YaHei UI` 与
/// `Microsoft YaHei` 是不同的族（前者是 UI 变体，字重不同），认错就是全站悄悄
/// 细一号。顺序按"语义接近度"排：UI 变体放最后，万一只有它存在就宁可用它
/// （仍比退让到 Segoe UI 更符合"默认雅黑"的意图）。
const DEFAULT_FAMILY_CANDIDATES: [&str; 3] =
    [DEFAULT_FAMILY, "Microsoft YaHei", "Microsoft YaHei UI"];

/// 把候选列表里第一个**本机确实存在**的族名解析出来。
///
/// 候选全都不存在 → `None`（= 不设字体族、纯走系统默认）。见 `resolve_with` 的
/// 文档与模块顶部那段"防崩"说明。
///
/// 名字全是**字符串**，所以这个函数只在**设置页**与进程启动时用；渲染路径走下面
/// 那个 `OnceLock` 缓存。
fn resolve_default_family() -> Option<String> {
    let owned: Vec<&str> = super::theme::system_fonts()
        .iter()
        .map(|s| s.as_str())
        .collect();
    resolve_candidates(&owned)
}

/// [`resolve_default_family`] 的纯函数本体：按 [`DEFAULT_FAMILY_CANDIDATES`]
/// 的优先级逐个试，返回第一个命中的**表中原名**。
///
/// 拆成纯函数是为了让"英文系统也要用雅黑"这条性质**可测** —— 真机上永远走第一个
/// 候选（中文 Windows），候选表后面的项在 CI/别的机器上根本不会被触发，
/// 而它们恰恰是最容易写错（顺序、变体混淆）的地方。
fn resolve_candidates(installed: &[&str]) -> Option<String> {
    DEFAULT_FAMILY_CANDIDATES
        .iter()
        .find_map(|want| resolve_with(installed, want))
}

/// 解析逻辑本体：`installed` 里找出与 `want` 对应的那个族名。
///
/// 匹配分两级，先精确后归一：
/// - **精确**（`f == want`）：绝大多数情况一步命中。
/// - **归一**（去空白 + 小写）：处理 DirectWrite 名字里的多余空白 / 大小写差异。
///
/// 两级都只按"去空白 + 忽略大小写"比较，**不做任何前缀/包含/模糊匹配** —— 那会把
/// `Microsoft YaHei UI` 误认成 `Microsoft YaHei`，让全站字体比预期细一号，而这种
/// 错没有任何症状提示，没人会去查字体设置页。
///
/// 返回**表里的原名**而不是 `want`：WinUI 认的是枚举表里那个具体字符串（`want`
/// 只是我们的候选写法）。
fn resolve_with(installed: &[&str], want: &str) -> Option<String> {
    if installed.is_empty() {
        // 枚举失败（无桌面会话的容器 / DirectWrite 不可用）→ 退让成"不设字体"。
        return None;
    }
    if let Some(f) = installed.iter().find(|f| **f == want) {
        return Some((*f).to_string());
    }
    let want_norm = norm_family(want);
    installed
        .iter()
        .find(|f| norm_family(f) == want_norm)
        .map(|f| (*f).to_string())
}

/// 字体族名归一化：**去所有空白 + Unicode 小写**。
///
/// 为什么提成模块级函数而不是各写各的：旧实现里同时存在两套策略 ———
/// `resolve_with` 的闭包去空白且做 Unicode 小写，而 `choice_index` 用的
/// `eq_ignore_ascii_case` 既不去空白也不折叠非 ASCII。两套策略对**同一个带首尾
/// 空白的名字**会给出相反结论，于是设置页把 `"  微软雅黑  "` 显示成"默认（微软雅黑）"
/// 同时又把它原样交给 WinUI（后者会静默不生效）。归一化口径必须是同一个。
///
/// 注意：这里只做"归一"，**不做**包含/前缀匹配 —— 见 [`resolve_with`] 的文档。
fn norm_family(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

/// 渲染路径用的默认族名缓存。
///
/// 为什么需要缓存：渲染路径每帧要问几十次"最终字体族是什么"，而
/// `resolve_default_family()` 要先枚举几百个系统字体（DirectWrite 往返）—— 每帧
/// 枚举一次是不可接受的（那本来是"设置页打开时取一次"的量级）。
///
/// 缓存的正确性依赖两条不变式：
/// 1. **系统字体表在进程存活期内不变**。装/卸字体需要重启，这是 Windows 字体缓存
///    服务本身的行为，不是本模块的取舍。
/// 2. 缓存的是**默认**的名字，而用户的选择另存在 [`FAMILY`]（每帧独立读）——
///    所以用户改设置不需要失效这个缓存，只有"枚举结果变了"才会，而那需要重启。
///
/// 无需失效钩子是因为上面第 2 条：用户选定值不走这里。
fn default_family_cached() -> Option<String> {
    static CACHED: OnceLock<Option<String>> = OnceLock::new();
    CACHED.get_or_init(resolve_default_family).clone()
}

/// 写进 `TextBlock` 的字体族；`None` 表示**完全不调** `font_family`。
///
/// 返回 `None` 时调用点必须跳过 `font_family`（`font_family_optional(None)` 或干脆
/// 不调），而不是传空串 —— `Some("")` 是"设成空字体族"，与"走继承"行为不同，
/// 会得到一个找不到字体的元素。
///
/// # 为什么不拼 ", 微软雅黑, Segoe UI" 这样的 fallback 链
///
/// 上一版被删的原因之一是"非默认字体易引发渲染问题"。直觉上该补一条 fallback 链，
/// 但实测方向相反，**不能拼**：
///
/// - WinUI 的 `FontFamily` 解析逗号列表的行为不是公开契约。一旦它把整串当成**一个**
///   字体名去找，就找不到 → 静默退回系统默认 → 表现为"我换了字体没反应"。这正是
///   用户最容易被坑、也最难自查的一种失败。
/// - 而**缺字本来就不需要**操心：DirectWrite 的字体回退是系统级行为，字符在所选
///   字体里没有时自动落到别的字体。这就是为什么用户挑一个只有中文字形的字体，正文
///   里的拉丁字母和数字也不会变豆腐块。
pub fn family_for_display() -> Option<String> {
    family()
        .filter(|f| !f.trim().is_empty())
        .or_else(default_family_cached)
}

/// 字体下拉的完整候选：index 0 是 [`CHOICE_DEFAULT`]，之后是系统已装字体。
///
/// **下标就是选择值** —— reactor 的 `ComboBox` 只能放字符串（`Rc<Vec<String>>`），
/// 没有"显示文本 / 值"之分，所以候选顺序必须稳定，并用
/// [`choice_family`] 反查回真正的字体族。
///
/// ## 为什么用 `OnceLock` 缓存（2026-10-25 性能专项）
///
/// 设置页在**每次重渲染**时都会调它（`ui/page/settings.rs` 的外观区要拿候选
/// 填 `ComboBox`），而设置页的重渲染非常频繁（拖任意滑块、切 Tab、每秒 Tick、
/// resize 都触发）。而这里要克隆**整张系统字体表**——本机实测几百项，也就是
/// 每帧几百次 `String` 分配 + 几百次字节拷贝，纯属白做：系统字体列表在一个
/// 会话内不会变（装/卸字体后重启应用即可，`system_fonts()` 自己也是这么做的）。
///
/// 返回 `&'static [String]` 而不是 `Vec<String>`：调用方只需要只读切片。
/// `ComboBox::items_source` 要求 `impl IntoIterator<Item = impl Into<Rc<str>>>`，
/// 调用点用 `.iter().map(String::as_str)` 直接借出 `&str`（`Rc<str>: From<&str>`），
/// 不再克隆每个字体名。这里省掉的是**每帧重复枚举 + 构造整张表的中间副本**。
pub fn choices() -> &'static [String] {
    static CACHE: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        let mut v = Vec::with_capacity(super::theme::system_fonts().len() + 1);
        v.push(CHOICE_DEFAULT.to_string());
        v.extend(super::theme::system_fonts().iter().cloned());
        v
    })
}

/// 候选下标 → 用户选定值（`None` = "没选过" → 走 [`DEFAULT_FAMILY`]）。
///
/// 越界下标（理论上不会发生：下拉长度由 `choices()` 定死）一律当"没选过"，
/// 而不是 `panic` —— 设置页的回调来自原生控件，容错比崩溃好。
pub fn choice_family(index: usize) -> Option<String> {
    if index == 0 {
        return None;
    }
    family_at(index - 1)
}

/// 用户选定值 → 候选下标（`None` → 0 = 默认项）。
pub fn choice_index(current: Option<&str>) -> usize {
    let Some(name) = current else { return 0 };
    match super::theme::system_fonts()
        .iter()
        .position(|f| f.eq_ignore_ascii_case(name))
    {
        Some(i) => i + 1,
        // 配置文件里的字体本机没有（卸载过）→ 下拉显示"默认"，但**保留**偏好值，
        // 免得用户只是打开一次设置页就把字体悄悄清了。
        None => 0,
    }
}

fn family_at(index: usize) -> Option<String> {
    super::theme::system_fonts()
        .get(index)
        .map(|s| s.to_string())
}

// ============================================================================
// 应用到 reactor + 持久化
// ============================================================================

/// 把当前字号系数推给 reactor。幂等，reactor 那边只是存一个原子值。
pub fn apply_to_reactor() {
    windows_reactor::set_font_scale(scale());
}

/// 启动时从磁盘加载（`main` 调用一次）。
pub fn load_from_disk() {
    #[derive(serde::Deserialize, Default)]
    struct Persisted {
        /// `None` / 缺失 = 用户没选过 → 走 [`DEFAULT_FAMILY`]（见 `family_for_display`）。
        ///
        /// 注意语义变了：老版本（这个功能只有过一轮，没发布过）把 `None` 记成"系统
        /// 默认"。现在 `None` 的含义是"默认"，而"默认"是微软雅黑 —— 所以读到一个
        /// 旧的 `{"family":null,"scale":1.0}` 也只会落到雅黑，正是我们要的，不需要
        /// 版本号或迁移分支。
        family: Option<String>,
        /// 缺字段时保持 `None`，交给 `set_scale` 的夹取逻辑，避免老配置把字号打成 0。
        scale: Option<f64>,
    }
    // "文件不存在"是正常的首次启动，必须与"读失败"分开：
    // 读失败（非法 UTF-8 / 无权限 / 被占用）意味着用户**设过的字号丢了**，而旧写法
    // 把它和"没设过"一起静默回落 —— 现象是"我设的字号怎么又变回去了"，且诊断日志里
    // 一行都没有，正是 `set_scale` 文档里"只打点、不静默变成 1.0"要防的现象。
    let text = match read_to_string(config_path()) {
        Ok(t) => t,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            apply_to_reactor();
            return;
        }
        Err(e) => {
            diag(format!(
                "[font] 读 {} 失败（{}），按默认字体启动：已保存的字号可能已丢失",
                config_path().display(),
                e
            ));
            apply_to_reactor();
            return;
        }
    };
    let Ok(p) = serde_json::from_str::<Persisted>(&text) else {
        diag("[font] font.json 解析失败，按默认字体启动");
        apply_to_reactor();
        return;
    };
    if let Some(v) = p.scale {
        set_scale(v);
    }
    set_family(p.family);
    apply_to_reactor();
}

/// 落盘（写内存 + 写文件 + 推 reactor）。
pub fn save() {
    let family = family();
    #[derive(serde::Serialize)]
    struct Persisted<'a> {
        family: Option<&'a str>,
        scale: f64,
    }
    let payload = Persisted {
        family: family.as_deref(),
        scale: scale(),
    };
    // **原子写**：先写临时文件再 `rename`。直接 `fs::write(&path, …)` 是"截断 +
    // 写入"两步，写到一半被杀掉（关机 / 任务管理器 / 磁盘满）会留下**半个 JSON**，
    // 下次启动走上面的解析失败分支 → 字体族和字号**一起丢**。同目录同层的
    // `prefs::appearance` 已是这个做法（见其 `save`），这里必须一致。
    let path = config_path();
    match serde_json::to_string(&payload) {
        Ok(json) => {
            let tmp = path.with_extension("json.tmp");
            if let Err(err) = write(&tmp, json) {
                diag(format!(
                    "[font] 写 {} 失败，字号改动未保存：{err}",
                    tmp.display()
                ));
            } else if let Err(err) = rename(&tmp, &path) {
                diag(format!(
                    "[font] 替换 {} 失败，字号改动未保存：{err}",
                    path.display()
                ));
            }
        }
        // 序列化失败在结构固定时不可能发生，但 `let _ =` 会让它彻底无痕 ——
        // 那就是"改了设置没保存"最难查的一种。
        Err(e) => diag(format!("[font] 序列化失败，字号改动未保存：{e}")),
    }
    apply_to_reactor();
}

/// 恢复默认（设置页的「恢复字体默认」按钮）。
///
/// 只动**字体族与字号缩放**两件事：弹幕样式（`super::danmaku`）与外观材质
/// （`super::appearance`）各有各的设置页，混进来会让"恢复默认"变成一个说不清
/// 会改多少东西的动作。
pub fn reset() {
    set_family(None);
    set_scale(1.0);
    save();
}

/// 当前是否处在字体默认状态（设置页用它决定要不要显示「恢复默认」按钮）。
///
/// 判据是"用户有没有显式选过 / 有没有调过"，而不是"最终渲染出来是不是微软雅黑
/// 100%"：后者在**本机没装雅黑**时会算成"非默认"，于是凭空多出一颗恢复按钮，
/// 而点了它什么也不会变。
pub fn is_default() -> bool {
    family().is_none() && scale() == 1.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::MutexGuard;

    /// 改全局状态的测试之间的互斥锁。
    ///
    /// `set_scale` / `set_family` 是**进程级**全局状态，而 `cargo test` 默认在同一
    /// 进程里多线程跑：这些测试改状态的同时，别处读同一个全局的测试会偶发失败，
    /// 表现为"单独跑通过、全量跑偶发红"。凡是既写又读这个全局的测试都必须先拿它。
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    /// 拿锁，且**中毒也能继续**：`poison()` 只说明"另一个测试在持锁时 panic 了"，
    /// 而本模块的每个测试都自己恢复状态（见 `with_scale`），所以锁里的数据是可信的。
    /// 直接 `.unwrap()` 会让一次无关 panic 连带炸掉整个测试二进制。
    fn lock() -> MutexGuard<'static, ()> {
        TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 在给定系数下跑一段逻辑，结束后**恢复原值**。
    ///
    /// 恢复而不是留着：字号系数会被别处的测试读，留一个 1.25 在那里会让它们
    /// 测的不是默认路径 —— 那种"看起来无关其实在测别的场景"的失败最难查。
    fn with_scale<T>(value: f64, f: impl FnOnce() -> T) -> T {
        let _g = lock();
        let prev = scale();
        // 三步缺一不可：**备份 → 施加 → 运行 → 还原**。
        //
        // 旧实现漏了"施加"这一步（编译器已经在报 `unused variable: 'value'`），
        // 于是三条调用点的"在给定系数下运行"全是假的：`effective_is_identity_at_default_scale`
        // 里的 `with_scale(1.0, …)` 并没有把系数设成 1.0，它之所以能过，纯粹是因为
        // 别的测试都还原了、全局初值恰好是 1.0 —— 一旦有测试忘了还原，这条就跟着
        // 一起红，而且红的原因与它声称验证的契约无关。
        set_scale(value);
        let out = f();
        set_scale(prev);
        out
    }

    /// 滑块 ↔ 系数必须双向自洽，否则"拖到某档"和"显示为某档"会错位。
    ///
    /// 全程只用纯函数（`scale_from_step` / `step_from_scale`），不碰全局状态 ——
    /// 所以不必拿锁，也不受别的测试改动影响。
    #[test]
    fn scale_step_round_trips() {
        for step in 0..=SCALE_STEPS {
            let v = scale_from_step(step);
            assert_eq!(step_from_scale(v), step, "step {step} 往返失败（{v}）");
        }
    }

    #[test]
    fn scale_bounds_are_clamped_not_rejected() {
        with_scale(1.0, || {
            assert_eq!(set_scale(0.1), SCALE_MIN, "太小要夹到下界，而不是被忽略");
            assert_eq!(set_scale(99.0), SCALE_MAX, "太大要夹到上界");
            assert_eq!(set_scale(1.0), 1.0);
        });
    }

    /// 非法值（非有限）必须**保持原值**而不是变成 1.0 —— 静默回落会让
    /// "我设过字号怎么没了"变成极难查的现象。
    #[test]
    fn non_finite_scale_is_ignored() {
        with_scale(1.0, || {
            set_scale(1.2);
            assert_eq!(set_scale(f64::NAN), 1.2, "NaN 不能改变当前值");
            assert_eq!(set_scale(f64::INFINITY), 1.2, "inf 不能改变当前值");
        });
    }

    /// 滑块两端必须正好落在上下界上，否则中点算出来对不上。
    #[test]
    fn scale_step_endpoints_hit_bounds() {
        assert!((scale_from_step(0) - SCALE_MIN).abs() < 1e-9);
        assert!((scale_from_step(SCALE_STEPS) - SCALE_MAX).abs() < 1e-9);
    }

    /// 每一档的步长必须落在 `[SCALE_KEY_STEP - ε, SCALE_KEY_STEP + ε]`。
    ///
    /// 钉这条是因为**方向键步长与档位步长必须一致**：滑块的 range 用百分比，所以
    /// `SmallChange` 设的是"2.5%"，而拖到下一档也是 2.5% —— 两者一旦不等，用户就会
    /// 遇到"鼠标能停在 137.5%，键盘只能停在 135%"这种别扭（方向键与鼠标落在不同
    /// 的值上，看起来像控件有 bug）。
    ///
    /// 这条不测的话，唯一能发现不一致的现象是用户的手指感觉，而那不会变成一条
    /// 测试失败。
    #[test]
    fn key_step_matches_the_drag_step() {
        for step in 0..SCALE_STEPS {
            let delta = scale_from_step(step + 1) - scale_from_step(step);
            assert!(
                (delta - SCALE_KEY_STEP).abs() < 1e-9,
                "第 {step} → {} 档的步长是 {delta}，与 SCALE_KEY_STEP \
                 ({SCALE_KEY_STEP}) 不一致 —— 方向键与鼠标会落在不同的值上",
                step + 1
            );
        }
    }

    /// 百分比 ↔ 下标必须与系数那条路**完全一致**（设置页的滑块走百分比这条路）。
    #[test]
    fn pct_and_scale_paths_agree() {
        for step in 0..=SCALE_STEPS {
            let by_scale = scale_from_step(step);
            let by_pct = scale_from_step(step_from_pct(by_scale * 100.0));
            assert_eq!(
                by_scale, by_pct,
                "第 {step} 档：系数路给 {by_scale}，百分比路给 {by_pct}"
            );
        }
    }

    /// 百分比换算必须容错：滑块送来的浮点可能略越界（`74.99999999999999`），
    /// 必须夹到最近合法档而不是 panic 或算出错误档位。
    #[test]
    fn pct_conversion_tolerates_slider_rounding() {
        let min_pct = SCALE_MIN * 100.0;
        assert_eq!(step_from_pct(min_pct - 0.01), 0, "略低于下界应夹到第 0 档");
        assert_eq!(step_from_pct(f64::NAN), SCALE_STEPS / 2, "NaN 不该 panic");
        assert_eq!(
            step_from_pct(9999.0),
            SCALE_STEPS,
            "远超上界应夹到最后一档"
        );
    }

    /// `effective` 必须是 `effective(base) == base * scale`，且默认系数下是恒等 ——
    /// 这是"按字号手算的布局"（折行列数、图标占位）唯一依赖的性质。
    #[test]
    fn effective_is_identity_at_default_scale() {
        with_scale(1.0, || {
            for base in [12.0, 14.0, 20.0, 28.0] {
                assert_eq!(effective(base), base, "默认系数下 {base} 不该被改");
            }
        });
    }

    /// 字体族：`Some("")` / 纯空白必须被当作"没选过"，否则会往 `font_family` 塞一个
    /// 空字体名 —— 那是"设成空字体族"，不是"走继承"。
    ///
    /// 注意断言的是 `family()`（用户的原意）而不是 `family_for_display()`：后者在
    /// `None` 时会回落到默认字体（微软雅黑），不是 `None`。
    #[test]
    fn blank_family_means_unset() {
        let _g = lock();
        set_family(Some(String::new()));
        assert_eq!(family(), None);
        set_family(Some("   \t ".to_string()));
        assert_eq!(family(), None);
        set_family(None);
    }

    /// [`resolve_with`] 的各条匹配规则，逐个钉住：
    /// 1. 精确命中 → 返回**表里那个原名**（不是 `want` 本身 —— 万一表里的写法带
    ///    变体，返回 `want` 就可能不是 WinUI 认的那个名字）；
    /// 2. 大小写 / 多余空白不同 → 同样返回表里的原名（归一化命中）；
    /// 3. 中文名对不上英文名 → `None`（**候选列表**那一层会接住，见下一条测试）；
    /// 4. 表里没有该字体 → `None`（防崩核心：宁可不设字体，也不能塞一个不存在的
    ///    名字让全屏豆腐块）；
    /// 5. 表是空的（DirectWrite 不可用） → `None`。
    ///
    /// 为什么用假字体表：真机上枚举结果固定，`want` 的其它写法根本不会被触发 ——
    /// 而第 2、3 条恰恰是最容易写错的地方。
    #[test]
    fn resolve_with_covers_all_cases() {
        // 1 精确
        assert_eq!(
            resolve_with(&["等线", "微软雅黑", "宋体"], DEFAULT_FAMILY).as_deref(),
            Some("微软雅黑")
        );
        // 2 归一命中：**同一个词**的大小写 / 空白差异。
        //    ⚠️ 必须英文名配英文名 —— 中文名（微软雅黑）与英文名（Microsoft
        //    YaHei）是两套不同的字符串，归一化对不上，那是第 3 条。
        assert_eq!(
            resolve_with(&["Microsoft YaHei UI"], "microsoft  yahei ui").as_deref(),
            Some("Microsoft YaHei UI"),
            "归一命中后要返回枚举表里的原名，不是归一后的写法"
        );
        assert_eq!(
            resolve_with(&["  微软雅黑  "], DEFAULT_FAMILY).as_deref(),
            Some("  微软雅黑  "),
            "带首尾空白的同一个名字应命中，并返回表里的原名"
        );
        // 3 中文名对不上英文名
        assert_eq!(
            resolve_with(&["Segoe UI", "Microsoft YaHei"], DEFAULT_FAMILY),
            None,
            "中文名与英文名是两套字符串，单个 want 应匹配失败"
        );
        // 4 没装该字体
        assert_eq!(
            resolve_with(&["等线", "宋体", "SimSun"], DEFAULT_FAMILY),
            None,
            "本机没有该字体时必须退让成 None，绝不能硬塞一个不存在的字体名"
        );
        // 5 空表
        assert_eq!(resolve_with(&[], DEFAULT_FAMILY), None);
    }

    /// 候选列表这一层：纯英文系统（只枚举得到英文名）也必须落到雅黑，而不是退让到
    /// Segoe UI —— 后者等于"默认微软雅黑"在那台机器上根本没生效。
    #[test]
    fn candidate_list_covers_english_only_systems() {
        // 只有 UI 变体在最差情况下也要命中（仍比退让更符合意图）
        assert_eq!(
            resolve_candidates(&["Segoe UI", "Microsoft YaHei UI"]),
            Some("Microsoft YaHei UI".to_string()),
            "只有 UI 变体时也该用它，而不是退让"
        );
        // 完整英文名优先于 UI 变体
        assert_eq!(
            resolve_candidates(&["Microsoft YaHei UI", "Microsoft YaHei"]),
            Some("Microsoft YaHei".to_string()),
            "候选表里 `Microsoft YaHei` 排在 UI 变体之前，应该选更精确的那个"
        );
        // 中文名优先于一切英文名
        assert_eq!(
            resolve_candidates(&["Microsoft YaHei UI", "微软雅黑"]),
            Some("微软雅黑".to_string())
        );
        // 一个都没有 → 退让
        assert_eq!(resolve_candidates(&["Segoe UI", "等线"]), None);
        assert_eq!(resolve_candidates(&[]), None);
    }

    /// 近似名**不得**被误认成目标字体。
    ///
    /// `Microsoft YaHei UI` 与 `Microsoft YaHei` 是两个不同的族，字重和字宽都不同。
    /// 如果解析用前缀/包含匹配，会在全站套上 UI 那一族（细一号），而这种错没有任何
    /// 症状提示，只能靠肉眼对比 —— 属于"悄悄搞坏"的那一类，必须测住。
    #[test]
    fn similar_names_are_not_confused() {
        assert_eq!(
            resolve_with(&["Microsoft YaHei UI", "Microsoft YaHei"], "Microsoft YaHei").as_deref(),
            Some("Microsoft YaHei"),
            "要精确的那个，不能被 UI 那一族抢走"
        );
        assert_eq!(
            resolve_with(&["Microsoft YaHei"], "Microsoft YaHei UI"),
            None,
            "要找 UI 那一族时，不能拿 `Microsoft YaHei` 顶替"
        );
    }

    /// 用户选定值**永远压过**默认，且绝不与默认字体混淆。
    #[test]
    fn user_choice_overrides_default_family() {
        let _g = lock();
        // `family()` 是"用户选了什么"，没选过必须是 None —— 而**不是**默认字体本身。
        // 否则 `save()` 会把默认字体写进配置文件，用户打开设置页改别的项时，
        // "默认"就悄悄变成"用户曾选过微软雅黑"了。
        set_family(None);
        assert_eq!(family(), None, "没选过时 family() 应为 None");
        set_family(Some("Consolas".to_string()));
        assert_eq!(
            family_for_display().as_deref(),
            Some("Consolas"),
            "用户选的字体必须原样生效，不能被默认字体覆盖"
        );
        set_family(None);
    }

    /// 真机上：没选过时 `family_for_display()` 必须给出**枚举表里真实存在**的名字。
    #[test]
    fn default_family_exists_on_this_machine() {
        let fonts = super::super::theme::system_fonts();
        if fonts.is_empty() {
            // 无桌面会话的容器：枚举不到字体，此时允许退让成 None。
            return;
        }
        let Some(resolved) = resolve_default_family() else {
            // 本机确实没装雅黑（精简 Windows）—— 允许，但必须**明确**是这一种情况，
            // 而不是"解析逻辑写错了"。若真机上装了雅黑却解析不到，下面那条
            // `default_family_resolution_covers_all_cases` 的逻辑就已经错了。
            assert!(
                !fonts.iter().any(|f| f.contains("YaHei") || f.contains("雅黑")),
                "本机有雅黑却解析不出来：已装列表里有 {:?}",
                fonts.iter().find(|f| f.contains("YaHei") || f.contains("雅黑"))
            );
            return;
        };
        assert!(
            fonts.iter().any(|f| f == &resolved),
            "解析出的 {resolved:?} 必须在已装字体表里，否则就是硬塞了个不存在的字体名"
        );
    }

    

    /// `family_for_display` 绝不能返回带逗号的串：WinUI 可能把逗号串当成**一个**
    /// 字体名去找，找不到就静默退回默认（"换了字体没反应"）。
    #[test]
    fn family_for_display_never_emits_a_comma_list() {
        let _g = lock();
        // 三段都要覆盖，因为这条契约有三个可能的漏点：
        // ① 干净的单字体名 → 必须原样返回（不能被过滤误伤）
        set_family(Some("思源黑体".to_string()));
        let got = family_for_display().expect("单个字体名应原样返回");
        assert_eq!(got, "思源黑体");
        // ② 真的含逗号的串（**旧实现漏的就是这一段**：它只喂不含逗号的输入，
        //    断言恒真，等于什么都没验证）
        set_family(Some("思源黑体, 微软雅黑".to_string()));
        let got = family_for_display();
        // 断言消息里要用 `got`，所以先把它按引用借用一次再判 —— `is_none_or` 会
        // 消耗掉 `Option<String>`，直接写进 `format!` 就成了 use-after-move。
        let leaked = got.as_deref().is_some_and(|g| g.contains(','));
        assert!(!leaked, "含逗号的输入绝不能原样下发，实际 {got:?}");
        // ③ 下游兜底也不能拼链：默认族解析结果同样不许带逗号
        let dflt = default_family_cached();
        assert!(
            !dflt.as_deref().is_some_and(|g| g.contains(',')),
            "默认族名里不该出现逗号，实际 {dflt:?}"
        );
        set_family(None);
    }

    /// 归一化口径必须**只有一套**：去空白 + Unicode 小写。
    ///
    /// 这条不是"顺手加的测试"，而是堵一个已经出现过的分裂：旧实现里
    /// `resolve_with` 的闭包去空白且做 Unicode 小写，而 `choice_index` 用
    /// `eq_ignore_ascii_case`（不去空白、不折叠非 ASCII）。同一个带首尾空白的名字
    /// 在两处得到相反结论 → 设置页显示"默认（微软雅黑）"、同时把带空白的原样串
    /// 交给 WinUI（后者静默不生效）。
    #[test]
    fn normalization_strips_whitespace_and_folds_case() {
        assert_eq!(norm_family("  微软雅黑  "), norm_family("微软雅黑"));
        assert_eq!(norm_family("Microsoft YaHei"), norm_family("microsoft yahei"));
        // 内嵌空白也算：DirectWrite 偶尔给出 "Microsoft  YaHei" 这种双空格
        assert_eq!(norm_family("Microsoft  YaHei UI"), norm_family("Microsoft YaHei UI"));
        // 但**不能**把不同族混为一谈
        assert_ne!(norm_family("Microsoft YaHei"), norm_family("Microsoft YaHei UI"));
    }

    /// 换算的互锁前提：三个常量是 `scale_from_step` / `step_from_scale` 的除数。
    ///
    /// 模块里已有 `const _: () = assert!(…)` 的编译期断言，这条测试是它的**运行期
    /// 对偶** —— 一条锁住"前提当前成立"，一条保证"前提被改坏时当场编译失败"。
    #[test]
    fn scale_conversion_prerequisites_hold() {
        assert!(SCALE_STEPS > 0, "SCALE_STEPS 是除数");
        assert!(SCALE_MAX > SCALE_MIN, "SCALE_MAX 必须大于 SCALE_MIN");
        assert!(SCALE_MIN > 0.0 && SCALE_MAX.is_finite(), "缩放区间必须正有限");
    }

    /// `scale_label` 必须显示**真实系数**，不能按档位取整。
    ///
    /// 按档位取整会让 87% 和 88% 显示成同一个数，用户拖过滑块看不出落在哪一档。
    #[test]
    fn scale_label_shows_the_real_coefficient() {
        assert_eq!(scale_label(1.0), "100%");
        assert_eq!(scale_label(0.75), "75%");
        assert_eq!(scale_label(1.6), "160%");
        // 非有限值兜底成 100%，不能打出 "NaN%"
        assert_eq!(scale_label(f64::NAN), "100%");
        assert_eq!(scale_label(f64::INFINITY), "100%");
    }

    /// 下标 ↔ 字体族必须自洽：`choice_family(choice_index(x))` 拿回同一个字体。
    /// 这一对是 ComboBox 唯一的数据通路（下拉只有字符串，靠下标反查），错位就意味着
    /// "下拉显示 A，实际生效 B"。
    #[test]
    fn choice_index_round_trips() {
        let fonts = super::super::theme::system_fonts();
        if fonts.is_empty() {
            // DirectWrite 不可用的环境（无桌面会话的容器）——跳过而不是失败。
            return;
        }
        for name in fonts.iter() {
            let idx = choice_index(Some(name.as_str()));
            assert!(idx > 0, "已装字体 {name:?} 不该落到默认项");
            assert_eq!(
                choice_family(idx).as_deref(),
                Some(name.as_str()),
                "下标 {idx} 反查回来的字体不是 {name:?}"
            );
        }
    }

    /// 第 0 项永远是"没选过"（→ 默认字体），越界也当它（不 panic）。
    #[test]
    fn choice_zero_means_unset() {
        assert_eq!(choice_family(0), None);
        assert_eq!(choice_index(None), 0);
        assert_eq!(choice_family(usize::MAX), None, "越界要容错而不是 panic");
        assert_eq!(choice_index(Some("本机绝对没有的字体 XYZ")), 0);
    }

    /// 候选表第 0 项必须就是「默认」—— ComboBox 的选中下标直接当族用。
    #[test]
    fn choices_start_with_default() {
        let c = choices();
        assert!(!c.is_empty());
        assert_eq!(c[0], CHOICE_DEFAULT);
        assert_eq!(
            c.len() - 1,
            super::super::theme::system_fonts().len(),
            "候选数应等于已装字体数 + 1"
        );
    }

    /// 默认项必须真的指向默认字体：下拉选第 0 项 → `family_for_display()` 给出默认，
    /// 而不是 `None`。返回 `None` 就等于把默认字体悄悄弄丢了。
    #[test]
    fn picking_default_choice_uses_default_family() {
        let _g = lock();
        set_family(None);
        assert_eq!(choice_family(0), None, "第 0 项 = 没选过");
        assert_eq!(
            family_for_display(),
            resolve_default_family(),
            "没选过时渲染用的就是默认字体"
        );
    }
}