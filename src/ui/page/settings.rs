//! 设置页：按「分组卡片 + 设置行」重组的信息架构（含线路选择与测速）。
//!
//! 纯渲染：状态在 app.rs（hooks 固定序列），本文件不做任何写盘/全局写入。
//!
//! ## 版式只有一套值
//!
//! 页面标题 20px / 组标题 16px / 行标题 14px / 说明 12px；右侧控件列固定
//! 220px；组间距 20px、组内行距 14px、卡片内边距 16px、圆角 8px（与全站
//! 卡片一致）。**不要在页面里另写字号/圆角字面量**——旧版设置页正是 8 档
//! 间距、12 档字号、4 种控件宽度策略混在一起才显得没有条理。
//!
//! ## 7 个分组（按用户视角，不按实现来源）
//!
//! 播放与画质 / 弹幕 / 外观与个性化 / 内容与推荐 / 社区片段跳过 / 网络与线路 /
//! 诊断与关于。每组 = 一张卡片（组标题 + 一句组摘要 + 一条分隔 + 若干行）。
//!
//! 组摘要（组标题下那行 12px）写的是"这一组管什么"，不是"这一组有什么控件"；
//! 排序按用户改动频率：最常改的画质/音质在最上，只用于排查的线路与诊断在最下。
//!
//! 行形态统一为 `row`：左列「标题（+ 可选说明）」占 STAR 自适应，右列控件
//! 固定宽 `CONTROL_W`(220px)。三种语义各有一个 helper（`row_switch` /
//! `row_button`），避免同一件事在 4 个地方各写一遍——开关的受控属性判值、按钮的
//! 圆角，都只在 helper 里存在一份。只有主题色的色板与线路列表不是行（前者是
//! 色块组，后者是复选框列表）。
//!
//! ## 技术内部信息不出现在主视图
//!
//! 节点代号（ali / 08c / tf_hw）、CDN 主机名、SponsorBlock 用户 ID、社区服务器
//! 地址、WBI、FPS 等一律收进「诊断与关于」的诊断信息里；主视图只留用户语言。
//! 线路列表内唯一的例外是每行名称下的「代号 · 主机名」次要说明——同一家云的
//! 多条线路名称相同（4 条「阿里云」、8 条「华为云融合CDN」），不给出标识用户
//! 根本无法区分自己勾的是哪一条。
//!
//! ## 这一页没有内部状态，也不该有
//!
//! 本函数是纯渲染、拿不到 `cx`，所以"设置搜索 / 分组折叠 / 页内锚点 / 恢复默认"
//! 这类需要一份跨拍 state 的能力一律不在这里硬做（用闭包捕获临时值假装 state，
//! 会在下一次重渲染时被打回）。它们连同所需的 app.rs 形参写在
//! `docs/research/ui-redesign-spec.md` 的「接线点」一节。
//!
//! 同理，`about_ui` 也受本文件顶部这组版式常量约束：**它的字号/圆角只允许取
//! `kit` 的 type-ramp 函数**（旧版关于页散落了 10 档字号字面量——
//! 32/28/18/17/15/13.5/12/11.5/11/10——外加 14 与 24 两种内边距，还写死了一处
//! `Color{a:0x28,255,255,255}` 白色占位底：后者在浅色主题下是白底叠白块，整块
//! "待补充"占位框直接看不见）。
//!
//! ## 区域节点 / 自定义节点（第二层选路）
//!
//! 「网络与线路」组里有三条与 B 站调度之外的选路有关的入口，数据层分别在
//! `api/cdn_nodes.rs` 与 `api/cdn.rs`：
//!
//! * **从节点列表选择**：一颗 `ComboBox` 承载节点表的全部节点（上游表当前是
//!   25 个地区 / 362 个 host），标签形如「上海 · 电信 01-01」，选中即写
//!   `node:<host>`；
//! * **更新节点列表**：`cdn_nodes::refresh()`（走网络，必须后台线程）；
//! * **自定义节点**：手动填 host（`cdn::select_custom`）+ 清除
//!   （`cdn::clear_custom`），生效时排他旁路枚举选择。
//!
//! 前两条的"无状态"做法与代价写在各自的行注释里；三者的写入都不会让任何组件
//! 重新 `view()`，所以这里有一处"借道重绘"：[`request_redraw`]（借
//! `prefs::appearance` 那条既有的广播链，**只传原值、不改外观**）。
//!
//! ### 唯一的页内跨拍状态
//!
//! 「手动输入节点」的输入框文本与上一次校验失败原因（[`MANUAL_INPUT`] /
//! [`MANUAL_ERROR`]）是本页**仅有的**两处跨拍 state。它们是**真源**而不是上面
//! 说的"假装 state 的临时值"：`TextBox` 只有 `on_text_changed(String)` 这条单向
//! 推送、没有任何读取当前文本的 API（`ElementRef<TextBox>` 也只暴露焦点/表面/
//! 媒体源那几类请求），而「应用」按钮是零参数回调——不落地成一份跨拍的值，按钮
//! 就永远读不到用户敲进去的内容。除此之外本页依旧"渲染时读全局、事件里写全局"，
//! 没有为任何渲染分支保存状态。

use std::sync::atomic::{AtomicBool, Ordering};

use windows_reactor::*;

use crate::prefs::appearance::{Appearance, Motion, ThemeMode};
use crate::api::cdn;
use crate::api::cdn_nodes;
use crate::api::node_speed;
use crate::prefs::net_adaptive;
use crate::ui::kit;
use crate::api::cdn::clear_custom;
use crate::api::cdn::select_custom;
use crate::api::risk_control;
use crate::core::diag;
use crate::core::window_bus::RiskChallenge;
use crate::core::window_bus::WindowRequest;
use crate::core::window_bus::request;
use crate::prefs::appearance::get;
use crate::prefs::appearance::set;
use crate::prefs::audio;
use crate::prefs::danmaku::DanmakuMergeSettings;
use crate::prefs::danmaku::MERGE_COSINE_OPTIONS;
use crate::prefs::danmaku::MERGE_DISTANCE_OPTIONS;
use crate::prefs::danmaku::MERGE_THRESHOLD_OPTIONS;
use crate::prefs::danmaku::MERGE_WINDOW_OPTIONS;
use crate::prefs::danmaku::block_words_from_text;
use crate::prefs::danmaku::block_words_to_text;
use crate::prefs::danmaku::load;
use crate::prefs::danmaku::rule_summary;
use crate::prefs::danmaku::save_block_words;
use crate::prefs::feed_mode::options;
use crate::prefs::font::SCALE_KEY_STEP;
use crate::prefs::font::SCALE_MAX;
use crate::prefs::font::SCALE_MIN;
use crate::prefs::font::choice_family;
use crate::prefs::font::choice_index;
use crate::prefs::font::choices;
use crate::prefs::font::family;
use crate::prefs::font::is_default;
use crate::prefs::font::reset;
use crate::prefs::font::save;
use crate::prefs::font::scale;
use crate::prefs::font::scale_from_step;
use crate::prefs::font::scale_label;
use crate::prefs::font::set_family;
use crate::prefs::font::set_scale;
use crate::prefs::font::step_from_pct;
use crate::prefs::font::step_from_scale;
use crate::prefs::playback;
use crate::prefs::playback::default_index;
use crate::prefs::sponsorblock::CATEGORIES;
use crate::prefs::sponsorblock::SegmentAction;
use crate::prefs::sponsorblock::Settings;
use crate::prefs::theme::PRESETS;
use crate::ui::color_picker_window::open_color_picker_window;
use std::cmp;
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::thread::Builder;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

/// 测速结果格式化：<1 MB/s 按 KB/s 显示（整数），≥1 MB/s 按 MB/s 显示（1 位小数）。
fn fmt_speed(mbs: f64) -> String {
    if mbs < 1.0 {
        format!("{:.0} KB/s", mbs * 1024.0)
    } else {
        format!("{:.1} MB/s", mbs)
    }
}

// 品牌色 / 文字 / 卡片色走 `crate::ui::kit` 的调色板真源（跟随系统明暗的函数）。
// 本文件此前自带一份拷贝，浅色主题下就是白底白字——不要再复制回来。

// ===================== 版式规格（全页唯一一组值） =====================

/// 组标题字号：全页只有这一种组标题形态（旧版 15px BOLD 与 12px caption 两套并存）。
const GROUP_TITLE_SIZE: f64 = 16.0;
/// 行标题（设置项名称）字号。
const ROW_LABEL_SIZE: f64 = 14.0;
/// 行说明 / 次要文字字号。
const ROW_DESC_SIZE: f64 = 12.0;
/// 右侧控件列固定宽度。
const CONTROL_W: f64 = 220.0;
/// 组内行间距。
///
/// 12 是 Windows 官方设置页的间距语义里"控件与标签之间"的档位（另一半是 8 与
/// 16）。旧值 14 不在任何一个官方档位上——它同时让"标题 + 说明"两行文字与下一行
/// 的间隙大于说明文字自身的行距，读起来像两段无关内容。
const ROW_GAP: f64 = 12.0;
/// 组与组之间的间距。
const GROUP_GAP: f64 = 20.0;
/// 卡片内边距 / 内容列左右留白。
const GROUP_PAD: f64 = 16.0;
/// 卡片 / 按钮圆角：与全站卡片一致（`kit::chip` 也是 8）。
const CARD_RADIUS: f64 = 8.0;
/// 页面左右内边距。
const PAGE_PAD: f64 = 16.0;
/// 内容列最大宽度（含左右内边距）。
///
/// 取 Windows 官方设置页的内容列上限 1000px：窗口再宽也不让设置项的说明文字被
/// 拉成一整行——行长超过约 100 个字符之后，读者会开始丢行。窄于 1000 时它不生效
/// （`max_width` 只封顶不撑开），所以小窗口下不受影响。
const CONTENT_MAX_W: f64 = 1000.0;

// ===================== 行 / 组 helper =====================

/// 一个设置行：左列标题（+ 可选说明）占 STAR 自适应，右列控件固定宽。
///
/// **必须用 `Grid` 两列，不能用横向 `StackPanel`**：横向 StackPanel 给子元素的
/// 是无限宽，放进里面的东西既不换行也无法右对齐——旧版「重新测速」按钮写了
/// `horizontal_alignment(Right)` 却毫无效果，根因就在这里；长说明文字也会被
/// 拉成一整行。STAR 列有确定宽度，说明才会换行。
///
/// `desc` 为空字符串时不渲染说明行。控件自身的对齐（如开关需要 `Right` 才能贴
/// 成一条控制列）由调用方声明，本函数只负责列宽与位置。
fn row(label: &str, desc: &str, control: impl Into<View>) -> View {
    let mut texts: Vec<View> = Vec::with_capacity(2);
    texts.push(
        kit::text_block(label)
            .font_size(ROW_LABEL_SIZE)
            .foreground(kit::text_primary())
            .text_wrapping(TextWrapping::Wrap)
            .into(),
    );
    if !desc.is_empty() {
        texts.push(
            kit::caption(desc)
                .font_size(ROW_DESC_SIZE)
                .foreground(kit::text_secondary())
                .text_wrapping(TextWrapping::Wrap)
                .into(),
        );
    }
    Grid::new()
        .columns([GridLength::Star(1.0), GridLength::Pixel(CONTROL_W)])
        .column_spacing(16.0)
        .vertical_alignment(VerticalAlignment::Center)
        .children((
            // 两个子元素各包一层 `Border` 承载网格位置：`children()` 返回的是
            // `View`，而附加属性（`grid_column`）只能挂在控件 builder 上。
            Border::new()
                .grid_column(0)
                .vertical_alignment(VerticalAlignment::Center)
                .content(
                    StackPanel::new().spacing(2.0).keyed_children(
                        texts
                            .into_iter()
                            .enumerate()
                            .map(|(i, v)| KeyedView::new(i as u64, v)),
                    ),
                ),
            Border::new()
                .grid_column(1)
                .vertical_alignment(VerticalAlignment::Center)
                .content(control),
        )).into()
}

/// 行尾开关：右对齐，使其右边缘与同列的下拉框对齐成一条控制列。
///
/// 圆角在这里统一（`ToggleSwitch` 模板默认走 `ControlCornerRadius` = 4px）：
/// 本页按钮/卡片是 [`CARD_RADIUS`]，开关漏写就是同一页两种圆角。
/// 本文件的 `ToggleSwitch` 只在本函数里构造一次，所以这一处覆盖全页所有开关行。
fn switch(is_on: bool, on_toggled: impl Fn(bool) + Clone + 'static) -> ToggleSwitch {
    ToggleSwitch::new()
        // ⚠️ 新版 `ToggleSwitch` 没有 `corner_radius`（控件圆角不可定制）。
        .is_on(is_on)
        .on_toggled(on_toggled)
        .horizontal_alignment(HorizontalAlignment::Right)
}

/// **开关行**：`row` 的开关变体，把"受控属性回弹"的判值收进 helper。
///
/// `ToggleSwitch::is_on` 是**受控属性**：每拍都要声明当前值，用户拨动由回调写回
/// state，下一拍声明的才是新值。但属性回写与组件重建会**再送一次同值事件**，不判
/// 值的话每次挂载都会多做一次落盘（UI 线程同步 `fs::write`）+ 一次整页广播重绘。
/// 本页原先 4 个开关行里，3 个完全没有判值（只有"性能浮层"那一处写了），收敛到
/// 这里之后漏判不再可能。
fn row_switch(
    label: &str,
    desc: &str,
    is_on: bool,
    on_toggle: impl Fn(bool) + Clone + 'static,
) -> View {
    row(
        label,
        desc,
        switch(is_on, move |on: bool| {
            if on != is_on {
                on_toggle(on);
            }
        }),
    )
}

/// **下拉行**：`row` 的下拉变体，把"受控属性回弹"的判值收进 helper。
///
/// `ComboBox::selected_index` 与 `ToggleSwitch::is_on` 一样是**受控属性**，而且
/// `put_SelectedIndex` 会触发**真实的** `SelectionChanged`（值没变也触发）：
/// 不判值的话，每次挂载/重建这个下拉都会走一遍回调 → 同步落盘 + 整页重绘。
/// 本页早期是三个下拉各自手写这段判值（画质/音质/片段时长），收敛到这里之后
/// 漏判不再可能。
///
/// 圆角也在这里统一（`ComboBox` 模板默认 4px）：本页按钮是 [`CARD_RADIUS`]，
/// 下拉漏写就掉回 4px —— 同一页两种圆角，正是用户反复投诉的"有的圆角有的直角"。
/// 本文件 7 处 `ComboBox::new()` 全部显式声明了 `corner_radius`。
fn combo_row<T: PartialEq + Copy + 'static>(
    label: &str,
    desc: &str,
    options: &'static [(T, &'static str)],
    current: T,
    on_pick: impl Fn(T) + Clone + 'static,
) -> View {
    let labels: Vec<String> = options.iter().map(|(_, l)| l.to_string()).collect();
    let idx = options.iter().position(|(v, _)| *v == current).unwrap_or(0);
    row(
        label,
        desc,
        ComboBox::new()
            .corner_radius(CARD_RADIUS)
            .items_source(labels)
            .selected_index(idx)
            .on_selection_changed({
                let cb = on_pick.clone();
                move |i: Option<usize>| {
                    if let Some(i) = i
                        && let Some((v, _)) = options.get(i)
                        && *v != current
                    {
                        cb(*v);
                    }
                }
            })
            .horizontal_alignment(HorizontalAlignment::Stretch),
    )
}

/// 「条数标记」下拉的取值 —— pakku `DANMU_MARK`（prefix/suffix/off）×
/// `DANMU_SUBSCRIPT`（下标 `₍N₎` / 方括号 `[xN]`）的组合。
///
/// 两个引擎字段在这里收成**一个**下拉：它们是同一件事的两个维度，分开成两行
/// 只会让用户多按一次（pakku 的 options 页也是在一处配的）。
#[derive(Clone, Copy, PartialEq)]
enum MarkOption {
    SubscriptPrefix,
    SubscriptSuffix,
    BracketedPrefix,
    BracketedSuffix,
    Off,
}

/// 下拉选项表（值与文案）。括号里的数字是**示例**：真实条数按实际簇大小渲染。
/// 明暗主题三态的下拉项。**必须与 `ThemeMode::ALL` 同序同长** ——
/// `combo_row` 靠 `position()` 按值反查下标，两边不一致会静默选错档。
const THEME_MODE_OPTIONS: &[(ThemeMode, &str)] = &[
    (ThemeMode::System, "跟随系统"),
    (ThemeMode::Light, "浅色"),
    (ThemeMode::Dark, "深色"),
];

const MARK_OPTIONS: &[(MarkOption, &str)] = &[
    (MarkOption::SubscriptPrefix, "₍23₎弹幕（默认，pakku 原版）"),
    (MarkOption::SubscriptSuffix, "弹幕₍23₎"),
    (MarkOption::BracketedPrefix, "[x23]弹幕"),
    (MarkOption::BracketedSuffix, "弹幕[x23]"),
    (MarkOption::Off, "不标条数"),
];

impl MarkOption {
    /// 从持久化设置还原下拉选中项（非法组合落回默认，与
    /// `DanmakuMergeSettings::clamp_to_ui_range` 的口径一致）。
    fn from_settings(s: &DanmakuMergeSettings) -> Self {
        match (s.mark_style.as_str(), s.mark_position.as_str()) {
            (_, "off") => Self::Off,
            ("bracketed", "suffix") => Self::BracketedSuffix,
            ("bracketed", _) => Self::BracketedPrefix,
            (_, "suffix") => Self::SubscriptSuffix,
            _ => Self::SubscriptPrefix,
        }
    }

    /// 写回设置（两个字段一起改，避免出现"下标 + 非法位置"这类中间态）。
    fn apply(self, s: &mut DanmakuMergeSettings) {
        let (style, position) = match self {
            Self::SubscriptPrefix => ("subscript", "prefix"),
            Self::SubscriptSuffix => ("subscript", "suffix"),
            Self::BracketedPrefix => ("bracketed", "prefix"),
            Self::BracketedSuffix => ("bracketed", "suffix"),
            Self::Off => ("subscript", "off"),
        };
        s.mark_style = style.to_string();
        s.mark_position = position.to_string();
    }
}

/// **按钮行**：右侧一颗「8px 圆角 + 与全站胶囊同 padding」的按钮。
///
/// 圆角必须在这里统一：`Button` 模板默认 4px，而本页色板按钮是 8px——页面里凡是
/// 漏写 `corner_radius` 的按钮就会掉回 4px，同一页出现两种圆角（旧版"自定义颜色"
/// 是 8px、"打开外观设置"与"重新测速"是 4px，就是这么来的）。
fn row_button(
    label: &str,
    desc: &str,
    text: impl Into<View>,
    on_click: impl Fn() + Clone + 'static,
) -> View {
    row_button_enabled(label, desc, text, true, on_click)
}

/// 同 [`row_button`]，但可以置灰。
///
/// **当前不适用时"禁用 + 说明原因"，而不是把整行藏起来**（Windows 官方设置页的
/// 做法）：用户需要知道"这个能力存在、为什么现在按不了"；直接不渲染会让人以为
/// 应用没提供这个功能。置灰时 `desc` 必须写清禁用理由（禁用控件旁边没有解释，
/// 用户只会当成 bug）。
fn row_button_enabled(
    label: &str,
    desc: &str,
    // 与 `Button::content(impl Into<View>)` 同型：写成 `impl Into<String>` 会在
    // 调用点炸 `View: From<impl Into<String>>`（`View` 只接受 `Into<View>`）。
    text: impl Into<View>,
    is_enabled: bool,
    on_click: impl Fn() + Clone + 'static,
) -> View {
    row(
        label,
        desc,
        Button::new()
            .is_enabled(is_enabled)
            .on_click(on_click)
            .corner_radius(CARD_RADIUS)
            .padding(Thickness::new(12.0, 5.0, 12.0, 5.0))
            .horizontal_alignment(HorizontalAlignment::Right)
            .content(text),
    )
}

/// 组内说明段落：12px 次要色、随列宽换行。组首的"这组是干什么的"用它，
/// 不要在调用点重复写字号/颜色（改造前本页有 5 处逐字重复这段排版三连）。
fn hint(text: impl Into<String> + AsRef<str>) -> View {
    kit::caption(text)
        .font_size(ROW_DESC_SIZE)
        .foreground(kit::text_secondary())
        .text_wrapping(TextWrapping::Wrap)
        .into()
}

/// **状态提示条**：说明"当前处于什么状态"，不是失败态（失败态走 `kit::inline_error`）。
///
/// 现在只用于线路区「已选满 `MAX_CDN` 条」——这时再勾一条会被静默拨回，用户需要
/// 一句明确的话解释"为什么点了没反应"。
///
/// 配色只用 `kit` 真源：中性底（`card_bg_hover`）+ 常态描边 + accent 文字。
/// accent **只出现在文字上**：拿它铺底或描边会与同页卡片抢视觉权重。
fn note_bar(text: impl Into<String> + AsRef<str>) -> View {
    Border::new()
        .corner_radius(CARD_RADIUS)
        .background(kit::card_bg_hover())
        .border_brush(kit::card_border())
        .border_thickness(Thickness::uniform(1.0))
        .padding(Thickness::new(12.0, 8.0, 12.0, 8.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            kit::caption(text)
                .font_size(ROW_DESC_SIZE)
                .foreground(kit::accent())
                .text_wrapping(TextWrapping::Wrap),
        )
        .into()
}

/// 组内**小节**标题：一张卡片里再分段时用（诊断区把"关于"与"诊断信息"分开）。
/// 14px 半粗正文色，与行标题同档但更粗，不再引入新字号。
fn sub_title(text: impl Into<String> + AsRef<str>) -> View {
    kit::body_strong(text).foreground(kit::text_primary()).into()
}

/// 「弹幕屏蔽规则」输入框的占位文案：三种最常用的写法各一条。
///
/// 三行分别代表"关键词 / 正则 / 类型"三种规则，用户扫一眼就知道该框收什么形状
/// 的内容。**不是**语法表——完整语法在紧随其后的 `hint(...)` 里（挑最常用的六
/// 种讲清楚，不照搬内核那张表）。
const DANMAKU_RULE_PLACEHOLDER: &str =
    "广告\nre:^\\d+$\ntype:repeat";

/// 分组卡片：统一的「组标题 + 一句组摘要 + 一条分隔线 + 组内行」形态。
///
/// 卡片同时解决了旧版「8 个区块黏成一片、只靠 12px 行距区分」的问题：
/// 组标题给出骨架，卡片描边给出边界。组摘要回答"这组管什么"——用户扫一眼就能
/// 决定要不要展开看细节，而不必逐行读设置项名称。
///
/// `summary` 为空字符串时不渲染摘要行（少数单行组用不上）。
fn group(title: &str, summary: &str, rows: Vec<View>) -> View {
    let mut head: Vec<View> = Vec::with_capacity(3);
    head.push(
        kit::text_block(title)
            .font_size(GROUP_TITLE_SIZE)
            .font_weight(FontWeight::SEMI_BOLD)
            .foreground(kit::text_primary())
            .into(),
    );
    if !summary.is_empty() {
        head.push(hint(summary));
    }
    // 一条 1px 分隔：高度靠 `height` 固定，宽度由 StackPanel 拉伸填满。
    head.push(
        Border::new()
            .height(1.0)
            .background(kit::card_border())
            .into(),
    );

    let mut items: Vec<View> = Vec::with_capacity(rows.len() + 1);
    items.push(
        StackPanel::new()
            .spacing(8.0)
            .keyed_children(
                head.into_iter()
                    .enumerate()
                    .map(|(i, v)| KeyedView::new(i as u64, v)),
            )
            .into(),
    );
    items.extend(rows);
    Border::new()
        .corner_radius(CARD_RADIUS)
        .background(kit::card_bg())
        .border_brush(kit::card_border())
        .border_thickness(Thickness::uniform(1.0))
        .padding(GROUP_PAD)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            StackPanel::new().spacing(ROW_GAP).keyed_children(
                items
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| KeyedView::new(i as u64, v)),
            ),
        ).into()
}

// ============ 区域节点 / 自定义节点：页内两处跨拍状态 + 重绘桥 ============

/// 「手动输入节点」输入框里的原始文本。
///
/// **为什么必须是模块级静态（而不是闭包捕获的值）**：`TextBox` 只通过
/// `on_text_changed(String)` 把文本**推**给回调，没有任何"读当前文本"的 API
/// （`ElementRef<TextBox>` 只暴露焦点/表面/媒体源那几类请求，没有取值），而
/// 「应用」按钮的 `on_click` 是零参数回调。若让按钮去捕获上一拍声明的 `text`，
/// 拿到的必然是旧值——本页**打字不重绘**（见下），捕获值不会跟着输入更新。
/// 因此输入框的文本有一份跨拍真源：输入框声明 `text(MANUAL_INPUT)`（受控），
/// `on_text_changed` 只写它，「应用」在点击的那一刻才读它。
///
/// 打字不重绘是刻意的：本页每次重渲染都会重建整棵树，逐字符重绘既浪费，也会
/// 反复 detach/attach `TextChanged`（`window/live.rs:1595` 记过这条：会打断
/// 输入法组合）。输入框自身的显示由 WinUI 负责，不依赖重绘。
static MANUAL_INPUT: Mutex<String> = Mutex::new(String::new());

/// 上一次点「应用」的失败原因（`cdn::select_custom` 返回的中文原因）；成功后清空。
///
/// 同 [`MANUAL_INPUT`]：原因要在**下一拍**的行说明里显示，而 `on_click` 里没有
/// 可写的渲染状态，只能落在这里等下一拍读。
static MANUAL_ERROR: Mutex<Option<String>> = Mutex::new(None);

/// 「弹幕屏蔽规则」编辑框里的原始多行文本。
///
/// 同 [`MANUAL_INPUT`]：`TextBox` 只有 `on_text_changed(String)` 这条单向推送，
/// 没有任何"读当前文本"的 API，而「应用」是零参数回调——不落地成一份跨拍的值，
/// 按钮永远读不到用户敲进去的内容。
///
/// 打字**不重绘**：逐字符重绘会重建整页，也会反复 detach/attach `TextChanged`
/// （`window/live.rs:1595` 记过这条：会打断输入法组合）。输入框自身的显示由
/// WinUI 负责。
static RULES_INPUT: Mutex<String> = Mutex::new(String::new());

/// 规则框是否已经用磁盘上的真实配置初始化过（**防"加载前的空串覆盖真实配置"**）。
///
/// 时序上本页读的是磁盘真值、没有异步窗口（见下面 `rules_seed...` 段的注释），
/// 但"渲染期读磁盘"这件事本身要防两件具体的事，它们都靠这个标志：
///
/// 1. **首帧**：`RULES_INPUT` 初值是空串，而它是**声明值**——不在渲染期从
///    `prefs::danmaku::load()` 回填，输入框第一次显示就是空的，用户以为自己的
///    规则没了；`on_text_changed` 的"同值忽略"又会把这次空值当成没发生，空串
///    就一直留在槽里，直到用户真的敲一个字符。
/// 2. **用户编辑之后**：一旦用户改过内容（槽里有值），任何后续重绘都**不再**
///    用磁盘值覆盖它——否则改一半再去点同页别的开关，输入框会被磁盘版本打回。
///
/// 标志一旦置位就不再复位（用户清空到空串也一样）：那表示"框里的内容现在由人
/// 负责"，磁盘值不再有发言权。因此本页后续任何一次重绘都不会吃掉用户正在编辑
/// 的文本。
static RULES_SEEDED: AtomicBool = AtomicBool::new(false);

/// 「更新节点列表」当前是否有一次刷新在途。两个用途：
///
/// 1. 连点按钮时不重复起线程、不重复下载同一张表；
/// 2. 在途时再点一次**只重绘本页**——后台线程没有唤醒 UI 的通道
///    （见 [`request_redraw`]），"更新完了"这件事本页无从被动得知，用户再点
///    一下就等于主动把已经写进内存的新表读出来画上。
static NODE_REFRESH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// 取这三个槽的锁（忽略 poisoning）：里面只是一段 UI 文本，某个线程早先崩掉
/// 留下的 poison 不该让设置页跟着崩。
fn input_lock<'a, T>(cell: &'a Mutex<T>) -> MutexGuard<'a, T> {
    cell.lock().unwrap_or_else(|p| p.into_inner())
}

/// 让设置页重画一次（本文件唯一的"请求重绘"手段）。
///
/// `settings_ui` 是纯渲染、拿不到 `cx`，也没有 app.rs 那条 `set_cdn_version`
/// 回调，但本页有三处改动发生在渲染之外、必须立刻反映到界面上：选中一个区域
/// 节点、应用/清除自定义节点。`cdn::select_multi` / `select_custom` /
/// `clear_custom` 只改内存与磁盘，不会让任何组件重新 `view()`。
///
/// 这里借道一条**已经存在**的唤醒链：`prefs::appearance::set()` 内部会
/// `notify_subscribers()`，而主窗口在 `Root::create` 里注册了订阅
/// （`app.rs:638` → `RootMsg::AppearanceChanged` → 整树重渲染）。传进去的是
/// `appearance::get()` 的**原值**，一个字段都不改；reactor 侧 backdrop / 材质
/// 与上一次相同，合成控制器不会重建（判据见 `prefs/appearance.rs:336-342`）。
/// 代价是 `set()` 会顺带 bump 一次外观版本号并请一次落盘（合并写、内容不变，
/// 见 `prefs/appearance.rs:428-461`）——在一次点击的频率上可以忽略。
///
/// ⚠️ **只能在 UI 线程调**：订阅者列表是 `thread_local`
/// （`prefs/appearance.rs:361`），从后台线程调不会唤醒任何窗口。
///
/// 待接线：app.rs 把 `set_cdn_version` 的一路 clone 也传进 `settings_ui`（形参
/// 见交付报告）之后，把本函数体换成 `set_version.call(version + 1)` 即可——
/// 整个文件只有这一处绕道，替换点唯一。
fn request_redraw() {
    set(get());
}

// 节点下拉的 362 个标签的**记忆化结果**：
// `(节点表版本, 实测统计代际, 标签列表)`。
//
// **`thread_local` 而非 `static`**：这份缓存只在设置页渲染路径被读写，而渲染
// 全程在 UI 线程；标签本身是 `Rc<Vec<String>>`（非 `Send`/`Sync`）。用
// `thread_local` 顺带免掉了全局锁，也就不必把标签换成 `Arc`——省一层原子操作。
thread_local! {
    static NODE_DDL_CACHE: std::cell::RefCell<Option<NodeDdlCache>> =
        const { std::cell::RefCell::new(None) };
}

/// [`NODE_DDL_CACHE`] 里的一项：`(节点表版本, 自适应统计代际, 全量扫描代际, 标签列表)`。
type NodeDdlCache = (u64, u64, u64, Rc<Vec<String>>);

/// 节点下拉的展开标签（见 `NODE_DDL_CACHE` 的说明）。
///
/// **每次渲染重算是纯浪费**：节点表只在用户点「更新节点列表」时才变
/// （版本号 = `cdn_nodes::updated_ms()`），而标签里嵌的实测值（`route_stats`）
/// 也只在后台采样线程拿到新样本时才变（代际 = `net_adaptive::stats_generation()`）。
/// 两者都没变就复用上次的 362 个 `String` —— 否则每次设置页渲染都要跑
/// 362 ×（`node_name` 的 `format!` + `route_stats` 的全局锁 + `cloned()`
/// + 两个 `format!`）≈ 2000 次分配 + 362 次全局锁。
///
/// 失效判据用**代际号**而不是"值相等"：值比较要对 362 个 String 逐个比，
/// 比构造它们本身还贵。
fn node_dropdown_labels(items: &[(String, String, String)], nodes_version: u64) -> Rc<Vec<String>> {
    let net_gen = net_adaptive::stats_generation();
    // 全量扫描（`api::node_speed`）的成绩也参与标签 → 它的代际同样要进失效判据。
    let scan_gen = node_speed::generation();
    // 命中路径：一次 `thread_local` 读 + 三次整数比较 + 克隆一个 Rc。
    if let Some(hit) = NODE_DDL_CACHE.with(|c| {
        let b = c.borrow();
        match &*b {
            Some((v, g, sg, labels))
                if *v == nodes_version && *g == net_gen && *sg == scan_gen =>
            {
                Some(labels.clone())
            }
            _ => None,
        }
    }) {
        return hit;
    }
    // 最快节点：**全量扫描优先**（它覆盖几百条，比自适应循环采过的那几条全得多），
    // 还没扫过时退回自适应采样的最优。
    let best_probed_node = node_speed::all_speeds()
        .first()
        .map(|s| s.host.clone())
        .or_else(|| {
            net_adaptive::top_rows(1)
                .first()
                .and_then(|r| cdn::node_host_of(&r.name).map(str::to_string))
        });
    let labels: Rc<Vec<String>> = Rc::new(
        items
            .iter()
            .map(|(region, host, title)| {
                // 三级优先：全量扫描成绩（覆盖全部节点）→ 扫描失败**原因**（回答
                // "这条为什么没数字"）→ 自适应循环采过的实测值。
                let metric = if let Some(s) = node_speed::speed_of(host) {
                    format!(
                        " · {} {}",
                        net_adaptive::fmt_mbps(s.mbps),
                        net_adaptive::fmt_ms(s.latency_ms)
                    )
                } else if let Some((reason, _)) = node_speed::failure_of(host) {
                    format!(" · {reason}")
                } else {
                    net_adaptive::route_stats(&cdn::node_name(host))
                        .filter(|s| s.samples > 0 && s.mbps > 0.0)
                        .map(|s| {
                            format!(
                                " · {} {}",
                                net_adaptive::fmt_mbps(s.mbps),
                                net_adaptive::fmt_ms(s.ttfb_ms)
                            )
                        })
                        .unwrap_or_default()
                };
                let star = if best_probed_node.as_deref() == Some(host.as_str()) {
                    "★ 实测最快 · "
                } else {
                    ""
                };
                format!("{star}{region} · {title}{metric}")
            })
            .collect(),
    );
    NODE_DDL_CACHE.with(|c| {
        *c.borrow_mut() = Some((nodes_version, net_gen, scan_gen, labels.clone()))
    });
    labels
}

/// 节点表"更新于"的相对时间。`updated_ms()` 为 0（从未成功）由调用方另行处理。
///
/// 用相对时间而不是绝对时刻：绝对时刻要转本地时区与日历（本项目没有日期时间
/// 依赖），而用户真正关心的只是"这份表新不新"。
fn fmt_age(updated_ms: u64) -> String {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let secs = now_ms.saturating_sub(updated_ms) / 1000;
    match secs {
        0..=59 => "刚刚".to_string(),
        60..=3599 => format!("{} 分钟前", secs / 60),
        3600..=86399 => format!("{} 小时前", secs / 3600),
        _ => format!("{} 天前", secs / 86400),
    }
}

/// [`NODE_REFRESH_IN_FLIGHT`] 的守卫：后台线程无论怎么结束（正常返回、`refresh()`
/// 内部 panic、甚至 spawn 失败——那时闭包连同它一起被丢弃）都会把标志落下。
/// 没有它，线程里的一次 panic 就会让按钮永远停在"更新中…"，而且再也起不了新的
/// 刷新（`swap` 每次都读到 true）。
struct RefreshFlag;

impl Drop for RefreshFlag {
    fn drop(&mut self) {
        NODE_REFRESH_IN_FLIGHT.store(false, Ordering::Relaxed);
    }
}

/// 「更新节点列表」：在**后台线程**里拉节点表，UI 线程一秒都不停。
///
/// `cdn_nodes::refresh()` 是同步阻塞的（内部 reqwest + `Service::block_on`，
/// 整请求超时 25s），只能由工作线程调用——直接放在按钮回调里会把消息循环按住
/// 最多 25 秒。用 `std::thread::Builder` 而不是 `api::spawn_background`：后者是
/// 把 **future** 交给 tokio runtime，而 `refresh()` 是同步函数，丢进 runtime 里
/// 再 `block_on` 会掉进 `api/mod.rs` 的兜底 runtime（多一份 runtime 与连接池）。
/// 线程给个名字，诊断/任务管理器里能认出来。
fn start_node_refresh() {
    if !NODE_REFRESH_IN_FLIGHT.swap(true, Ordering::Relaxed) {
        let flag = RefreshFlag;
        let spawned = Builder::new()
            .name("cdn-nodes-refresh".to_string())
            .spawn(move || {
                // 只是把守卫绑进闭包，保证它活到这次刷新结束
                let _flag = flag;
                // 结果不用：成功条数 / 失败原因都由 `refresh()` 自己写进诊断
                // （`core::diag`），这里再报一次只会重复。
                let _ = cdn_nodes::refresh();
            });
        if let Err(err) = spawned {
            // 起不了线程（句柄耗尽）。标志不用手工落下：闭包连同里面的守卫在这里
            // 就被丢弃，Drop 已经把它清了。
            diag::diag(format!("[cdn-nodes] 刷新线程创建失败：{err}"));
        }
    }
    // 无论本次是"真起了一次刷新"还是"在途时的重复点击"，都重绘一次本页：前者
    // 让按钮切到"更新中…"、说明改口（本页拿不到后台线程的完成通知，这是"点了
    // 有反应"的唯一来源；若线程已经跑完，这一次重绘就直接把新表画上）；后者就是
    // 用户主动来取新数据的动作。
    request_redraw();
}

/// 读 [`MANUAL_INPUT`] 并应用为自定义节点，把结果写进 [`MANUAL_ERROR`]。
///
/// 成功与失败都 [`request_redraw`] 一次：成功要让"当前生效"的行说明与已选摘要
/// 立刻改口，失败要把中文原因显示出来——两者都是下一拍才看得见的。
///
/// 归一化与校验（完整 URL 只取 host；纯 host 禁含 `/ ? #` 与空格）**全在
/// `api/cdn.rs::normalize_custom_host` 里**，这里不重复实现一份判据，只负责
/// 把 `select_custom` 返回的那句原因显示出来。
fn apply_manual_input() {
    let text = input_lock(&MANUAL_INPUT).clone();
    match select_custom(&text) {
        Ok(_) => *input_lock(&MANUAL_ERROR) = None,
        Err(reason) => {
            // 成功那条由 `select_custom` 自己写诊断；失败它只返回 Err，这里补一条
            diag::diag(format!("[cdn] 自定义节点输入无效：{reason}"));
            *input_lock(&MANUAL_ERROR) = Some(reason);
        }
    }
    request_redraw();
}

/// 清除自定义节点（回到枚举选择）并立刻重绘。清的是 `/cdn_custom.json` 与内存
/// 里的自定义 host；`cdn.json` 里的枚举旧值即刻恢复（`cdn::clear_custom` 语义）。
fn clear_custom_node() {
    clear_custom();
    // 上一次的校验失败已经没有意义了（自定义节点都没了）
    *input_lock(&MANUAL_ERROR) = None;
    request_redraw();
}

/// 规则编辑框的内容 → 弹幕屏蔽规则，并落盘（「应用」按钮）。
///
/// 拆行/去空行/去重/限条数的判据**全在 [`crate::prefs::danmaku::block_words_from_text`]
/// 里**，这里不重复实现一份——设置页显示一套、内核生效另一套是这类功能的经典
/// 翻车方式。
///
/// 写盘走 [`crate::prefs::danmaku::save_block_words`]（读-改-写：只替换
/// `block_words`，不碰同一份文件里的字号/透明度/描边/阴影——那些是播放器面板的
/// 地界），而不是自己拼 JSON 落盘。落盘完成后**用规范化结果回填输入框**：磁盘
/// 上真正存的是什么，框里就显示什么（空行与重复项当场消失，而不是等下次打开
/// 设置页才发现"怎么少了一条"）。
///
/// 不重绘**不行**：行说明要改成"已应用 N 条"、说明文字要跟着条数变；而重绘
/// 不会覆盖输入框内容——[`RULES_SEEDED`] 已置位，渲染期那段回填分支不会再从
/// 磁盘取值覆盖用户正在编辑的文本。
fn apply_danmaku_rules() {
    // 锁即取即放：本文件另外几处输入框链路也要取 [`input_lock`]，嵌套持锁是
    // 自找的死锁位（`input_lock` 忽略 poisoning，但不忽略锁序问题）。
    let text = {
        let mut input = input_lock(&RULES_INPUT);
        let was_empty = input.is_empty();
        // 用户从没编辑过、框也是空的那一刻点了「应用」：先把磁盘真值**当成用户
        // 的输入**（而不是写一个空表下去把磁盘上的规则清掉）。这是"加载前空串
        // 覆盖真实配置"的兜底保护——正常路径上渲染期已经回填过，这里只在"首帧
        // 回填还没跑到、按钮已经被点"这种竞态下兜住。
        if was_empty && !RULES_SEEDED.load(Ordering::Relaxed) {
            *input = block_words_to_text(&load().block_words);
        }
        input.clone()
    };

    let words = block_words_from_text(&text);
    save_block_words(words.clone());

    // 回填规范化结果（用户没改过的也行：这是磁盘真值）。
    *input_lock(&RULES_INPUT) = block_words_to_text(&words);
    RULES_SEEDED.store(true, Ordering::Relaxed);

    diag::diag(format!(
        "[danmaku] 屏蔽规则已应用：{}",
        rule_summary(&words)
    ));
    request_redraw();
}

/// CDN 选路名的**用户可读名**（主标题）。
///
/// 入参是**选路名**而不是 `CDN_LIST` 里的条目：选路一共三种（见 `api/cdn.rs`
/// 的 `resolve_host`），其中两种不在静态表里——`node:<host>` 的标签要按 host
/// 去节点表里反查（`cdn_nodes::label_of`），`custom` 的 host 存在
/// `cdn::custom_host()` 里。旧签名只吃 `&Cdn`，两种运行期选路一律经 `find()`
/// 回落成 `CDN_LIST[0]`（`api/cdn.rs:131-136`），于是把自定义节点显示成
/// "自动选择（B 站调度，推荐）"——恰好把用户唯一需要知道的那件事说反。
///
/// 内置枚举沿用 `desc` 形如 `ali（阿里云）` / `08c（华为云融合CDN）` 的括号内
/// 中文名：括号前的代号不是用户语言。`default` 的语义是"不替换 host、用播放
/// 接口自己返回的那个"（`host` 为空），即跟随 B 站调度。
fn cdn_display_name(name: &str) -> String {
    match name {
        "default" => "自动选择（B 站调度，推荐）".to_string(),
        "backup" => "官方备用地址".to_string(),
        _ => {
            // 区域节点：名称里就是 host，可读标签要问节点表（表没加载时回落 host）
            if let Some(host) = cdn::node_host_of(name) {
                return match cdn_nodes::label_of(host) {
                    Some(label) => format!("区域节点（{label}）"),
                    None => format!("区域节点（{host}）"),
                };
            }
            // 自定义节点：host 是它唯一的标识，由调用方按需补（摘要里补、诊断里
            // 用 `resolve_host` 补）；这里只给类别名，避免同一句话里出现两遍 host
            if name == cdn::CUSTOM_NAME {
                return "自定义节点".to_string();
            }
            let desc = cdn::find(name).desc;
            match desc.split_once('（') {
                Some((_, inner)) => inner.strip_suffix('）').unwrap_or(desc).to_string(),
                None => desc.to_string(),
            }
        }
    }
}

/// 线路行名称下的次要说明（`代号 · 主机名` 一类）。没有可展示标识的返回 `None`。
///
/// 与 [`cdn_display_name`] 同样按"选路名"分三种：
/// * 内置枚举 → `代号 · 主机名`（同名的多条线路——阿里云 ×3、华为云融合CDN ×6
///   ——靠代号区分）；代号与主机名**只出现在这里**，不作主标题；
/// * 区域节点 → `区域节点 · 可读标签`（拿不到标签时给 host）；
/// * 自定义节点 → `自定义 · host`；
/// * `default` / `backup` → `None`（用的是接口返回的原 host，没有标识可言）。
fn cdn_node_ident(name: &str) -> Option<String> {
    if let Some(host) = cdn::node_host_of(name) {
        return Some(match cdn_nodes::label_of(host) {
            Some(label) => format!("区域节点 · {label}"),
            None => format!("区域节点 · {host}"),
        });
    }
    if name == cdn::CUSTOM_NAME {
        return cdn::custom_host().map(|host| format!("自定义 · {host}"));
    }
    let entry = cdn::find(name);
    if entry.host.is_empty() {
        None
    } else {
        Some(format!("{} · {}", entry.name, entry.host))
    }
}

/// 诊断信息一行：`名称：值`（12px 次要色，长值换行）。
fn diag_line(name: &str, value: &str) -> View {
    kit::caption(format!("{name}：{value}"))
        .font_size(ROW_DESC_SIZE)
        .foreground(kit::text_secondary())
        .text_wrapping(TextWrapping::Wrap)
        .into()
}

/// 选路方式的选项表（**模式选择**下拉；`自适应` 不是一条线路，见 `api/cdn.rs`）。
const ROUTE_MODE_OPTIONS: &[(cdn::Mode, &str)] = &[
    (cdn::Mode::Auto, "自适应（推荐）"),
    (cdn::Mode::Manual, "手动指定"),
];

/// 手动线路列表的**渲染顺序**：按实测评分从高到低（不是固定顺序）。
///
/// 排序键（口径见 `prefs::net_adaptive::display_score`）：
/// 1. 引擎实测分（吞吐 + 延迟，后台持续复测）优先；
/// 2. 没有引擎数据时退回"手动测速的吞吐"折算分（延迟未知，降半档，保证
///    "真正按吞吐+延迟评过分"的线路排在它前面）；
/// 3. 都没有 → 排最后，并保持 `CDN_LIST` 的固定顺序（稳定排序，不制造随机序）。
///
/// **自适应模式下返回空表**：列表只在手动模式渲染——自适应不参与测速/排序，
/// 用户什么都不选（用户产品决定），列表的数据源为空就一行都不会渲染。
fn ordered_cdn_entries(manual_mode: bool) -> Vec<&'static cdn::Cdn> {
    let mut rows: Vec<(Option<f64>, &'static cdn::Cdn)> = if manual_mode {
        cdn::CDN_LIST
            .iter()
            .map(|c| {
                // 排序取点测成绩里较好的那一路（任一被限速都说明这条线路有问题）。
                // 取 max 而不是 min：min 会把"音频本来就小"变成劣势。
                let manual_mbs = crate::api::cdn_speed::get(c.name)
                    .map(|s| s.video_mbs.max(s.audio_mbs))
                    .unwrap_or(0.0);
                (net_adaptive::display_score(c.name, manual_mbs), c)
            })
            .collect()
    } else {
        Vec::new()
    };
    rows.sort_by(|a, b| match (a.0, b.0) {
        (Some(x), Some(y)) => y.partial_cmp(&x).unwrap_or(cmp::Ordering::Equal),
        (Some(_), None) => cmp::Ordering::Less,
        (None, Some(_)) => cmp::Ordering::Greater,
        (None, None) => cmp::Ordering::Equal,
    });
    rows.into_iter().map(|(_, c)| c).collect()
}

/// 线路行的右侧实测值（**真实测量**；测不到就明说，绝不显示空的 `-`）。
///
/// 历史：旧版这里一律显示 `-`（用户截图反馈："让用户选，却不给他任何依据"），
/// 后来改成"引擎评分优先、点测兜底" —— 那一步引入了新问题（见下）。
///
/// **现在只有一种样子、只有一个来源**：数据源就是**点测成绩**
/// （见 `api::cdn_speed` 的模块头）。混排两套口径正是用户投诉的"前后不一"：
/// 点测是 1.5MB 突发下载、自适应循环是小样本复测，同一条线路能差 2~3 倍，而旧
/// 实现还把后台复测**排在点测前面**，于是"刚测出 15 MB/s，勾选一下再看就变成
/// 5 MB/s"。后台复测不在这里显示 —— 它服务选路，要看它去诊断浮层。
fn cdn_row_metrics(name: &str) -> String {
    match crate::api::cdn_speed::get(name) {
        Some(s) if s.video_mbs > 0.0 || s.audio_mbs > 0.0 => format!(
            "视 {} / 音 {} · {}",
            fmt_speed(s.video_mbs),
            fmt_speed(s.audio_mbs),
            fmt_age(s.measured_ms)
        ),
        _ => "未测 · 点「重新测速」".to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn settings_ui(
    testing: bool,
    on_multi_select: impl Fn(Vec<String>) + Clone + 'static,
    on_test: impl Fn() + Clone + 'static,
    current_appearance: Appearance,
    on_open_appearance: impl Fn() + Clone + 'static,
    // 性能诊断浮层开关：写回 `appearance::debug_overlay`（实现在 app.rs）。
    // 走回调而不是在这里直接 `appearance::set`，与本文件其它设置项同款——
    // 设置页只负责渲染。
    on_debug_overlay: impl Fn(bool) + Clone + 'static,
    prefer_qn: u64,
    on_prefer_qn: impl Fn(u64) + Clone + 'static,
    // 免登录 1080P（匿名请求 playurl 时带 try_look + dm_img_* 四件套）。
    // 与上面同款：传值 + 回调，本页不直接写盘。
    no_login_1080p: bool,
    on_no_login_1080p: impl Fn(bool) + Clone + 'static,
    // 默认视频编码（AVC / HEVC / AV1）。取流时用它选 `dash.video[]` 里同清晰度
    // 的哪一条流。与上面同款：传值 + 回调。
    codec: crate::model::Codec,
    on_codec: impl Fn(crate::model::Codec) + Clone + 'static,
    // 明暗主题三态（跟随系统 / 浅色 / 深色）
    theme_mode: ThemeMode,
    on_theme_mode: impl Fn(ThemeMode) + Clone + 'static,
    // 字体（系统枚举下拉）/ 主题色（预设 + 选色盘）/ 音质偏好
    // 字体下拉框保留（持久化仍有效），但新库删了 set_default_font_family，运行时不再应用
    accent_argb: u32,
    on_accent: impl Fn(u32) + Clone + 'static,
    audio_qn: u64,
    on_audio_qn: impl Fn(u64) + Clone + 'static,
    // 空降助手（SponsorBlock）
    sb: Settings,
    on_sb: impl Fn(Settings) + Clone + 'static,
    // 首页推荐算法（web/APP）
    feed_mode: u8,
    on_feed_mode: impl Fn(u8) + Clone + 'static,
    // 弹幕合并（core::danmaku_merge）：总开关 + 时间窗/字距/余弦/放大。
    // 与 sponsorblock 同款：传值 + 回调，本页不直接写盘。
    merge: DanmakuMergeSettings,
    on_merge: impl Fn(DanmakuMergeSettings) + Clone + 'static,
) -> View {
    // ===================== 1. 播放与画质 =====================
    let mut rows_play: Vec<View> = Vec::new();
    let qn_labels: Vec<String> = playback::OPTIONS
        .iter()
        .map(|(_, l)| l.to_string())
        .collect();
    let qn_idx = playback::OPTIONS
        .iter()
        .position(|(v, _)| *v == prefer_qn)
        // 回落按**值**反查（`default_index`），不写死魔数下标 —— `OPTIONS`
        // 加过档（9 → 12 项）之后魔数会静默指到别的画质上（原来 `unwrap_or(4)`
        // 在 9 项时指的是 1080P60，本来就不是默认的 1080P）。
        .unwrap_or_else(default_index);
    rows_play.push(row(
        "默认画质",
        "打开视频时优先使用的清晰度。选「自动」时随网速自适应升降档；选定固定档位后不再自动切换。\
         没有该清晰度时自动取最接近的一档。已打开的视频不受影响，下次打开时生效。",
        ComboBox::new()
            .corner_radius(CARD_RADIUS)
            .items_source(qn_labels)
            .selected_index(qn_idx)
            .on_selection_changed({
                // ⚠️ 防重入死循环（同音质下拉）：值相同则忽略
                let cb = on_prefer_qn.clone();
                let current = prefer_qn;
                move |i: Option<usize>| {
                    if let Some(i) = i {
                        if let Some((v, _)) = playback::OPTIONS.get(i) {
                            if *v != current {
                                cb(*v);
                            }
                        }
                    }
                }
            })
            .horizontal_alignment(HorizontalAlignment::Stretch),
    ));
    // 免登录 1080P：匿名用户默认只能拿到 360P/480P，这一条把它拉到 720P+1080P。
    //
    // 放在「播放与画质」分组而不是「网络」是因为它作用在 **playurl 请求参数**上，
    // 用户心智是"我能看多清晰"，不是"我走哪条线路"。
    rows_play.push(row_switch(
        "免登录 1080P",
        "未登录时也请求 1080P。匿名默认只能拿到 360P/480P，这里会额外带上 B 站\
         的试看与设备指纹参数把它们抬到 720P+1080P。\n\
         上限就是 1080P —— 1080P 高码率 / 60 帧 / 4K / HDR 需要账号等级，匿名拿不到。\
         登录后本项不生效（B 站会按账号等级直接给流）。",
        no_login_1080p,
        on_no_login_1080p,
    ));
    // 解码策略：默认硬解（D3D11VA），打开失败自动回退软解（Erika 内建回退，
    // 无手动选项——用户要求策略自动化）
    let audio_labels: Vec<String> = audio::OPTIONS
        .iter()
        .map(|(_, l)| l.to_string())
        .collect();
    let audio_idx = audio::OPTIONS
        .iter()
        .position(|(v, _)| *v == audio_qn)
        .unwrap_or(2);
    rows_play.push(row(
        "默认音质",
        "打开视频时优先使用的音质；没有该音质时自动取最接近的一档。\
         已打开的视频不受影响，下次打开时生效。",
        ComboBox::new()
            .corner_radius(CARD_RADIUS)
            .items_source(audio_labels)
            .selected_index(audio_idx)
            .on_selection_changed({
                // ⚠️ 防重入死循环：创建时设置 selected_index 会触发
                // SelectionChanged → bump 状态 → 整页重渲染 → ComboBox 重建
                // → 再次触发……值相同则忽略，断开循环
                let cb = on_audio_qn.clone();
                let current = audio_qn;
                move |i: Option<usize>| {
                    if let Some(i) = i {
                        if let Some((v, _)) = audio::OPTIONS.get(i) {
                            if *v != current {
                                cb(*v);
                            }
                        }
                    }
                }
            })
            .horizontal_alignment(HorizontalAlignment::Stretch),
    ));

    // 默认视频编码。B 站对**同一清晰度**通常同时下发 AVC/HEVC/AV1 三条流，
    // 选哪条是客户端的事（见 `model::Codec` 的对照表）。
    //
    // 为什么默认 AVC 而不是"省码率的 HEVC"：兼容性优先。老设备 / 老解码器 /
    // 远程播放下 HEVC 可能直接黑屏或走软解卡成幻灯片。想要省带宽的用户自己切。
    let codec_labels: Vec<String> = crate::model::Codec::ALL
        .iter()
        .map(|c| c.label().to_string())
        .collect();
    let codec_idx = crate::model::Codec::ALL
        .iter()
        .position(|c| *c == codec)
        .unwrap_or(0);
    rows_play.push(row(
        "默认编码",
        "同一清晰度下 B 站会给三条流，这里决定优先用哪条。\n\n\
         AVC (H.264)：兼容性最好，任何设备都能播，但同画质码率最高。\n\
         HEVC (H.265)：同画质码率约为 AVC 的一半（实测省 37~50%），省流量，\
         但老设备可能硬解不了。\n\
         AV1：码率也低，但硬解覆盖面最窄。\n\n\
         播放中也可以用控制栏的编码按钮立即切换。\n\n\
         ⚠️ 那颗按钮**会同时改掉这里的默认编码**（两者是同一份设置），\
         所以下次打开其它视频也会用它 —— 它不是临时切换。",
        ComboBox::new()
            .corner_radius(CARD_RADIUS)
            .items_source(codec_labels)
            .selected_index(codec_idx)
            .on_selection_changed({
                // ⚠️ 同「默认音质」：创建时 selected_index 会触发回调，靠
                // "值相同则忽略"断开重渲染→再触发的死循环。
                let cb = on_codec.clone();
                let current = codec;
                move |i: Option<usize>| {
                    if let Some(i) = i {
                        if let Some(c) = crate::model::Codec::ALL.get(i) {
                            if *c != current {
                                cb(*c);
                            }
                        }
                    }
                }
            })
            .horizontal_alignment(HorizontalAlignment::Stretch),
    ));

    // ===================== 2. 弹幕（合并刷屏弹幕） =====================
    //
    // 引擎是 `core::danmaku_merge`（pakku.js 思路），**参数全部一一映射到
    // `MergeParams`**，默认值就是 `MergeParams::default()`（放大门槛 5 / 对数底 5
    // 取 pakku 原版；其余照搬 PiliNara `storage_pref.dart:741-786`）——
    // 这里不另立一套默认值。
    let mut rows_dm: Vec<View> = Vec::new();
    // 末行是**当前生效参数**（`DanmakuMergeSettings::describe`）：改任一项时整页
    // 重渲染，这一行立刻跟着变——用户在设置页就能确认自己到底配了什么。
    rows_dm.push(hint(format!(
        "同一波里反复出现的相同/相似弹幕会并成一条，并在文本前标出条数（如「₍23₎哈哈哈哈」）；\
         条数超过下方门槛的那些还会按倍率放大字号（默认：6 条约 1.1 倍、10 条约 1.4 倍、\
         20 条约 1.9 倍、100 条约 2.9 倍），所以屏幕上能直接看出哪句话正在被集体刷屏。\
         代价是画面上的弹幕总条数会明显变少——这正是合并的目的，观感会比原来清净；\
         想要原来那种满屏热闹可以关掉第一个开关。\
         合并前后的真实条数在播放器左上角的诊断小浮窗里（点它可以展开完整面板）：\
         即使某个视频一条重复弹幕都没有，那里也会显示「无重复」。\n当前参数：{}。",
        merge.describe()
    )));
    rows_dm.push(row_switch(
        "合并刷屏弹幕",
        "默认开启。关闭后弹幕逐条显示（与本次改动前的行为完全一致）。\
         改动立刻生效——正在播放的视频会用新设置重新合并一次，不必重新打开。",
        merge.enabled,
        {
            let cb = on_merge.clone();
            let base = merge.clone();
            move |on: bool| {
                let mut next = base.clone();
                next.enabled = on;
                cb(next);
            }
        },
    ));
    rows_dm.push(combo_row(
        "条数标记",
        "合并后的弹幕上标出「几条并成了一条」。pakku 原版是**前缀下标**（₍23₎文本）；\
         标记与放大是两件独立的事——没到放大门槛的弹幕照样带标记。",
        MARK_OPTIONS,
        MarkOption::from_settings(&merge),
        {
            let cb = on_merge.clone();
            let base = merge.clone();
            move |opt: MarkOption| {
                let mut next = base.clone();
                opt.apply(&mut next);
                cb(next);
            }
        },
    ));
    rows_dm.push(combo_row(
        "放大门槛",
        "一个簇里重复条数**超过**这个门槛才开始放大字号（没超过的仍然合并、仍然标条数，只是字号不变）。\
         默认 5 是 pakku 原版；PiliNara 用的是 7。门槛调到最低那档时合并弹幕明显更大。",
        MERGE_THRESHOLD_OPTIONS,
        merge.enlarge_threshold,
        {
            let cb = on_merge.clone();
            let base = merge.clone();
            move |v: u32| {
                let mut next = base.clone();
                next.enlarge_threshold = v;
                cb(next);
            }
        },
    ));
    rows_dm.push(combo_row(
        "时间窗",
        "多久之内出现的相似弹幕算同一波。时间窗越大合并得越狠（默认 20 秒）。",
        MERGE_WINDOW_OPTIONS,
        merge.window_ms,
        {
            let cb = on_merge.clone();
            let base = merge.clone();
            move |v: i64| {
                let mut next = base.clone();
                next.window_ms = v;
                cb(next);
            }
        },
    ));
    rows_dm.push(combo_row(
        "允许的字面差异",
        "两条弹幕差几个字还算同一条。0 = 只合并完全相同的；数值越大越激进（默认 5）。",
        MERGE_DISTANCE_OPTIONS,
        merge.max_distance,
        {
            let cb = on_merge.clone();
            let base = merge.clone();
            move |v: i32| {
                let mut next = base.clone();
                next.max_distance = v;
                cb(next);
            }
        },
    ));
    rows_dm.push(combo_row(
        "相似度判定",
        "字面不完全相同时，再按 2-gram 余弦判断像不像。「不计相似度」= 只按字面合并（默认 45）。",
        MERGE_COSINE_OPTIONS,
        merge.max_cosine,
        {
            let cb = on_merge.clone();
            let base = merge.clone();
            move |v: i32| {
                let mut next = base.clone();
                next.max_cosine = v;
                cb(next);
            }
        },
    ));
    rows_dm.push(row_switch(
        "识别谐音弹幕",
        "把弹幕转成拼音（无声调音节）后再比一次，于是「耗子尾汁」和「好自为之」这种\
         同音不同字的刷屏也会并成一条。默认开启；如果发现不该合并的谐音被合并了，可以关掉。",
        merge.use_pinyin,
        {
            let cb = on_merge.clone();
            let base = merge.clone();
            move |on: bool| {
                let mut next = base.clone();
                next.use_pinyin = on;
                cb(next);
            }
        },
    ));
    rows_dm.push(row_switch(
        "合并后放大字号",
        "被合并的条数越多字号越大（默认门槛 6 条约 1.1 倍、10 条约 1.4 倍、100 条约 2.9 倍，\
         按 pakku 的 ln(count)/ln(5) 曲线）。关闭后合并照样进行、条数标记照旧，只是字号不变。",
        merge.enlarge,
        {
            let cb = on_merge.clone();
            let base = merge.clone();
            move |on: bool| {
                let mut next = base.clone();
                next.enlarge = on;
                cb(next);
            }
        },
    ));

    // ===================== 弹幕屏蔽规则（结构化规则引擎） =====================
    //
    // 规则字符串存在 `prefs::danmaku::DanmakuStyle::block_words`，随布局配置下发
    // 给 Erika（`to_erika` → `DanmakuLayoutConfig::block_words` → 内核
    // `danmaku::rules::DanmakuRuleSet`）。写错的规则不会崩、也不影响其它规则，
    // 只是被跳过并计数（诊断浮窗的「规则错误 N 条未生效」）。
    //
    // 与上面几行的**结构性差别**（所以它不是一个 `row()` 行）：内容是多行文本，
    // 行高远大于其它行；把 220px 的控件列塞一个多行框，输入区会窄到看不清一条
    // 正则。所以这里用「标题 / 说明 / 全宽输入框 + 右下角圆角按钮」的块式排版，
    // 与「主题色」「动画」两块同款（它们也是撑满卡片、不走 220px 控件列）。
    //
    // 文本真值与"是否已初始化"两个槽见 [`RULES_INPUT`] / [`RULES_SEEDED`]：
    // 渲染期把磁盘真值回填进空框，用户一旦改过就不再用磁盘值覆盖。
    if !RULES_SEEDED.load(Ordering::Relaxed) {
        let mut input = input_lock(&RULES_INPUT);
        if input.is_empty() {
            *input = block_words_to_text(&load().block_words);
        }
        // 读到了内容就把标志置位（含"磁盘上本来就一条没有"的空表：那同样是
        // 真实配置，再回填还是空）。
        RULES_SEEDED.store(true, Ordering::Relaxed);
    }
    let rules_text = input_lock(&RULES_INPUT).clone();
    let rules_desc = format!(
        "一行一条。写错的规则会跳过并计数（不影响其它规则）；改完点「应用」立刻对正在播放的视频生效，\
         不必重开——正在播放的窗口最多半秒内收到新规则，屏幕上被屏蔽掉的弹幕会当场消失或重新出现。\
         当前已应用：{}。",
        rule_summary(&load().block_words)
    );
    let rules_editor = StackPanel::new().spacing(8.0).children((
        kit::text_block("屏蔽规则")
            .font_size(ROW_LABEL_SIZE)
            .foreground(kit::text_primary()),
        hint(rules_desc),
        // ⚠️ 迁移（2026-10-24 合并后）：`TextBox` **又回到** `new()` 无参 +
        // `.text(初值)` setter 的形态（上一轮曾是 `new(初值)` + `.text()` 已移除，
        // 那条注释现在正好相反——留着会误导下一次迁移，所以直接改写）。
        TextBox::new()
            .text(rules_text.clone())
            // ⚠️ 多行：`accepts_return(true)` 才能输入换行，`NoWrap` 让每条规则
            // 各占一行显示（规则里出现 `/`、`:` 都是常态，不必按词折行）。
            .accepts_return(true)
            .text_wrapping(TextWrapping::NoWrap)
            .font_size(ROW_DESC_SIZE)
            .height(120.0)
            .placeholder_text(DANMAKU_RULE_PLACEHOLDER)
            .on_text_changed({
                let declared = rules_text.clone();
                // ⚠️ 新版 `on_text_changed` 的载荷是 `Rc<str>`。
                move |text: Rc<str>| {
                    // ⚠️ 受控属性回弹：`text` 每拍都声明，组件重建/属性回写会再送
                    // 一次**同值** TextChanged（`MANUAL_INPUT` 那条链同样的判值）。
                    if text.as_ref() == declared.as_str() {
                        return;
                    }
                    // 只写槽、不重绘：逐字符重绘会重建整页，也会反复
                    // detach/attach TextChanged（打断输入法组合）。
                    RULES_SEEDED.store(true, Ordering::Relaxed);
                    *input_lock(&RULES_INPUT) = text.to_string();
                }
            }),
        Button::new()
            .on_click(apply_danmaku_rules)
            // 圆角/内边距沿用本文件的按钮约定（`row_button_enabled` 同款）：
            // 模板默认 4px，漏写就会在同一页出现两种圆角。
            .corner_radius(CARD_RADIUS)
            .padding(Thickness::new(12.0, 5.0, 12.0, 5.0))
            .horizontal_alignment(HorizontalAlignment::Right)
            .content("应用"),
    ));
    rows_dm.push(rules_editor.into());
    rows_dm.push(hint(
        "直接写文字 = 关键词（如「广告」）；ci:文字 = 忽略英文大小写；re:表达式 = 正则（如 re:\\d+）；\
         type:scroll / type:top / type:repeat = 按类型屏蔽（另有 type:bottom / type:reverse / type:color）。",
    ));
    // 逐条核对过"当前唯一可用来源（点播 XML）到底拿不拿得到这个字段"之后才这么写：
    // 点播弹幕只提供 `user_hash`（`api::video::danmaku_raw` 填 `user_id`、用户名留空
    // 串、等级留 0），所以 `[用户名]` 在这份客户端上没有任何命中的可能。宁可明说
    // 它点了也没用，也不留一句让人误以为能用的说明——"界面上看起来有能力、实际
    // 没效果"正是用户反复拒绝的东西。
    rows_dm.push(hint(
        "len:>60 = 屏蔽超过 60 字的（len:<4 / len:5-30 同理）；<用户标识> = 屏蔽该用户（标识见弹幕 XML 的 user_hash）。\
         [用户名] = 按用户名屏蔽：当前版本的弹幕来源不提供用户名与用户等级，这条写法（以及 level: 系列）不会命中。",
    ));

    // ===================== 3. 播放辅助（社区片段跳过） =====================
    let mut rows_assist: Vec<View> = Vec::new();
    // 隐私披露：这个开关一打开就会联网，而且是**把你在看什么发给第三方**。
    // 说明必须放在开关**上面**——勾完再解释等于先做了再告知。默认关闭
    // （见 `prefs/sponsorblock.rs` 的 `Settings::default`）。
    rows_assist.push(hint(
        "由 BilibiliSponsorBlock 社区众包标记赞助、广告、过场等片段，播放时自动跳过。\
         默认关闭；开启后会把当前视频的信息发送到第三方社区服务器，才能取回它的片段标记。",
    ));
    rows_assist.push(row_switch(
        "启用自动跳过",
        "开启后，播放器按下面各类片段的设置自动跳过。",
        sb.enabled,
        {
            let cb = on_sb.clone();
            let s = sb.clone();
            move |on: bool| {
                let mut s2 = s.clone();
                s2.enabled = on;
                cb(s2);
            }
        },
    ));
    let min_options = [
        (0.0f64, "不限制"),
        (1.0, "1 秒"),
        (2.0, "2 秒"),
        (5.0, "5 秒"),
    ];
    let min_idx = min_options
        .iter()
        .position(|(v, _)| (v - sb.min_duration).abs() < 0.01)
        .unwrap_or(1);
    rows_assist.push(row(
        "忽略过短的片段",
        "短于所选时长的片段不跳过，避免频繁打断。",
        ComboBox::new()
            .corner_radius(CARD_RADIUS)
            .items_source(
                min_options
                    .iter()
                    .map(|(_, l)| l.to_string())
                    .collect::<Vec<_>>(),
            )
            .selected_index(min_idx)
            .on_selection_changed({
                // ⚠️ 防重入死循环（同画质/音质下拉）：`put_SelectedIndex`
                // 会触发**真实的** SelectionChanged（值没变也触发），
                // 因此每次挂载/重建这个下拉都会回调一次；不判值的话，
                // 紧跟着就是 `sponsorblock::save`（UI 线程同步
                // to_string_pretty + fs::write 落盘）再 bump cdn_version
                // 整页重渲染。值相同则忽略，断开这个循环。
                let cb = on_sb.clone();
                let sb_base = sb.clone();
                let current = sb.min_duration;
                move |i: Option<usize>| {
                    if let Some(i) = i {
                        if let Some((v, _)) = min_options.get(i) {
                            if *v != current {
                                let mut s2 = sb_base.clone();
                                s2.min_duration = *v;
                                cb(s2);
                            }
                        }
                    }
                }
            })
            .horizontal_alignment(HorizontalAlignment::Stretch),
    ));
    rows_assist.push(row_switch(
        "跳过时显示提示",
        "跳过片段时在播放器上弹一条提示。",
        sb.show_toast,
        {
            let cb = on_sb.clone();
            let s = sb.clone();
            move |on: bool| {
                let mut s2 = s.clone();
                s2.show_toast = on;
                cb(s2);
            }
        },
    ));
    rows_assist.push(row_switch(
        "上报跳过统计",
        "把你跳过了哪些片段也上报给社区服务器（用于统计）；本地跳过行为不受影响。",
        sb.track_stats,
        {
            let cb = on_sb.clone();
            let s = sb.clone();
            move |on: bool| {
                let mut s2 = s.clone();
                s2.track_stats = on;
                cb(s2);
            }
        },
    ));
    // 各类别动作：10 项排成两列网格（塞进 `row` 的「左标签 + 右控件」形态要占
    // 10 行，两列更紧凑）。
    //
    // 行数由 `CATEGORIES.len()` 现算（`div_ceil`），**不假设数量整除列数**：
    // 末行只剩一个单元格也照常渲染，加一个类别不会 panic。
    //
    // "恢复默认动作"这一行的存在理由：10 个下拉铺在网格里，改乱了没有任何回退
    // 路径。清空 `actions` 即回落到 `CATEGORIES` 那张默认表（`prefs/sponsorblock.rs`
    // 的 `default_action`）——它同时清掉旧版本残留的未知类别键，比逐项改回来可靠。
    rows_assist.push(row_button(
        "片段类型动作",
        "每类片段可单独选择处理方式；总开关关闭时这些设置不生效。",
        "恢复默认动作",
        {
            let cb = on_sb.clone();
            let s = sb.clone();
            move || {
                let mut s2 = s.clone();
                s2.actions.clear();
                cb(s2);
            }
        },
    ));
    let action_labels = [
        "禁用（不跳过）",
        "总是跳过",
        "仅本次播放跳过一次",
        "显示手动跳过按钮",
    ];
    let action_idx = |a: SegmentAction| -> usize {
        match a {
            SegmentAction::Disabled => 0,
            SegmentAction::AlwaysSkip => 1,
            SegmentAction::SkipOnce => 2,
            SegmentAction::ManualButton => 3,
        }
    };
    let cat_grid = {
        let mut cells: Vec<View> = Vec::with_capacity(CATEGORIES.len());
        for (i, (cat, label, default_action)) in
            CATEGORIES.iter().enumerate()
        {
            // current 由本格算出（当前类别动作，Copy），供回调判值
            let current = sb.actions.get(*cat).copied().unwrap_or(*default_action);
            cells.push(
                StackPanel::new()
                    .spacing(4.0)
                    // 附加属性要在 `children()` 之前声明（`children()` 返回 `View`）
                    .grid_row((i / 2) as i32)
                    .grid_column((i % 2) as i32)
                    .children((
                        kit::text_block(*label)
                            .font_size(ROW_LABEL_SIZE)
                            .foreground(kit::text_primary())
                            .text_wrapping(TextWrapping::Wrap),
                        ComboBox::new()
                            .corner_radius(CARD_RADIUS)
                            // 直接喂静态数组：`IntoIterator<Item = &str>` 由
                            // items_source 内部转 String，省掉每帧 10 次 collect。
                            .items_source(action_labels)
                            .selected_index(action_idx(current))
                            .on_selection_changed({
                                // ⚠️ 防重入死循环（同画质/音质下拉）：值没变也会收到
                                // SelectionChanged。这里比另两处更要命——回调体除了落盘
                                // （sponsorblock::save 同步写盘 + bump cdn_version），还会往
                                // `actions` 里写一条类别动作，等于每帧都把持久化文件内容改一遍。
                                // 值相同则忽略，断开这个循环。
                                let cb = on_sb.clone();
                                let s = sb.clone();
                                let cat = cat.to_string();
                                move |i: Option<usize>| {
                                    if let Some(i) = i {
                                        let a = match i {
                                            1 => SegmentAction::AlwaysSkip,
                                            2 => SegmentAction::SkipOnce,
                                            3 => SegmentAction::ManualButton,
                                            _ => SegmentAction::Disabled,
                                        };
                                        if a != current {
                                            let mut s2 = s.clone();
                                            s2.actions.insert(cat.clone(), a);
                                            cb(s2);
                                        }
                                    }
                                }
                            })
                            .horizontal_alignment(HorizontalAlignment::Stretch),
                    )).into(),
            );
        }
        let row_count = CATEGORIES.len().div_ceil(2);
        Grid::new()
            .columns([GridLength::Star(1.0), GridLength::Star(1.0)])
            .rows((0..row_count).map(|_| GridLength::Auto).collect::<Vec<_>>())
            .column_spacing(16.0)
            .row_spacing(12.0)
            .keyed_children(
                cells
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| KeyedView::new(i as u64, v)),
            )
    };
    rows_assist.push(cat_grid.into());

    // ===================== 4. 外观与个性化 =====================
    let mut rows_look: Vec<View> = Vec::new();
    // 明暗主题三态（跟随系统 / 浅色 / 深色）。放这一组的**第一个** —— 它决定
    // 其余所有外观项（主题色、材质、圆角、诊断浮层）的呈现前提，放后面会被
    // 埋在列表中段，而改明暗是"看一眼就想改"的那类操作。
    rows_look.push(combo_row(
        "明暗主题",
        "跟随系统会随 Windows 的深浅色设置自动切换；强制浅色/深色后系统怎么变都不影响本应用。\n\
         切换后立即生效，无需重启。",
        &THEME_MODE_OPTIONS,
        theme_mode,
        on_theme_mode,
    ));
    let preset_swatch = |(name, argb): &(&str, u32)| -> View {
        let selected = *argb == accent_argb;
        // 真 `Button`（不是 `Border + on_tapped`）：色块是一组单选，用户要能先"扫一眼
        // 并试出"每格可点——hover 高亮 + 按下反馈 + 焦点框 + 回车/空格激活都是按钮
        // 模板自带的。选中态仍然靠**色块外圈的 accent 描边 + 标签变 accent 色**表达
        // （描边挪到内层色块上，因为按钮的 chrome 会盖住外层那个框）。
        Button::new()
            .corner_radius(CARD_RADIUS)
            .padding(8.0)
            .on_click({
                let cb = on_accent.clone();
                let argb = *argb;
                move || cb(argb)
            })
            .content(
                StackPanel::new()
                    .spacing(4.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .children((
                        Border::new()
                            .width(40.0)
                            .height(24.0)
                            // 描边吃掉 2px：不额外撑大色块，选中与未选中占用同一块
                            // 面积，切换时这一行不会整体抖一下。
                            .border_thickness(Thickness::uniform(if selected { 2.0 } else { 0.0 }))
                            .border_brush(if selected { kit::accent() } else { kit::card_bg() })
                            .corner_radius(4.0)
                            .background(Color {
                                a: ((*argb >> 24) & 0xFF) as u8,
                                r: ((*argb >> 16) & 0xFF) as u8,
                                g: ((*argb >> 8) & 0xFF) as u8,
                                b: (*argb & 0xFF) as u8,
                            }),
                        kit::caption(*name).foreground(if selected { kit::accent() } else { kit::text_secondary() }),
                    )),
            ).into()
    };
    let mut accent_block: Vec<View> = Vec::with_capacity(4);
    accent_block.push(
        kit::text_block("主题色")
            .font_size(ROW_LABEL_SIZE)
            .foreground(kit::text_primary())
            .into(),
    );
    accent_block.push(
        kit::caption("按钮、选中态与高亮都跟随这个颜色。")
            .font_size(ROW_DESC_SIZE)
            .foreground(kit::text_secondary())
            .text_wrapping(TextWrapping::Wrap)
            .into(),
    );
    accent_block.push(
        // 色块不放进 `row` 的 220px 控件列：六格 + 间距已经宽于该列，会被裁掉。
        // 横向 StackPanel 在这里只做"一行排开"（无右对齐需求），宽度随内容自适应。
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .keyed_children(
                PRESETS
                    .iter()
                    .enumerate()
                    .map(|(i, p)| KeyedView::new(i as u64, preset_swatch(p))),
            ).into(),
    );
    // 选色盘：弹窗（点"自定义颜色…"按钮打开，避免大色盘占满设置页）。
    // 圆角与同组其它按钮统一（旧版漏了这条，会掉回按钮模板的 4px）。
    accent_block.push(
        Button::new()
            .corner_radius(CARD_RADIUS)
            .on_click({
                let argb = accent_argb;
                move || open_color_picker_window(argb)
            })
            .horizontal_alignment(HorizontalAlignment::Left)
            // 文案不带 emoji：旧版是"🎨 自定义颜色…"。emoji 不是图标体系的一部分，
            // 字体缺字时直接变方框，而且它与同一张卡片里的色板按钮（纯色块）不同源。
            .content("自定义颜色…").into(),
    );
    rows_look.push(
        StackPanel::new()
            .spacing(10.0)
            .keyed_children(
                accent_block
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| KeyedView::new(i as u64, v)),
            ).into(),
    );
    // 动画档位：**直接摆在设置页**，不跟材质 / 圆角一起藏进「外观」窗口。
    //
    // 为什么不留在外观窗口：材质、圆角、亚克力浓度都是"窗口长什么样"的一次性
    // 配置，翻不翻得到只影响观感；而动画档位是**全站里唯一一个动态画面敏感用户
    // 必须能立刻关掉的开关**（前庭敏感 / 晕动症）。藏在"设置页 → 外观与材质 →
    // 打开外观设置"的二级窗口里，等于没给——实测反馈正是"设置里翻不到动画选项"。
    //
    // 布局用"标题 + 说明 + 一行胶囊"的块式（与上面的「主题色」同款），不走
    // `row()`：`row()` 的控件列只有 `CONTROL_W` 宽，四颗胶囊排不下会被裁掉。
    //
    // 这里**直接写 `appearance::set`**，而不是像本文件其它设置项那样走回调：
    // `settings_ui` 的参数表已经有 16 个，再加一条要动 `app.rs` 的调用点；
    // 而 `appearance::set` 内部会广播订阅链（`prefs/appearance.rs`），`app.rs`
    // 正是订阅者（→ `RootMsg::AppearanceChanged` → 整树重渲染），本页的
    // `current_appearance` 随之更新，选中态不会停在旧档上。外观窗口里那一份读的是
    // 同一个真源（`prefs::appearance`），两处入口天然一致。
    {
        let motions: Vec<View> = Motion::ALL
            .iter()
            .map(|motion| {
                let motion = *motion;
                kit::chip(
                    motion.label(),
                    motion == current_appearance.motion,
                    move || {
                    // 值没变就不写：`set()` 会 bump 版本号并请一次落盘，点同档
                    // 不该产生一次无谓的广播 + 写盘。
                    let current = get();
                    if current.motion != motion {
                            set(Appearance { motion, ..current });
                    }
                    },
                )
            })
            .collect();
        let mut motion_block: Vec<View> = Vec::with_capacity(3);
        motion_block.push(
            kit::text_block("动画")
                .font_size(ROW_LABEL_SIZE)
                .foreground(kit::text_primary())
                .into(),
        );
        motion_block.push(
            kit::caption(
                "控制全站过渡时长：列表卡片的悬停反馈、登录弹窗的入场。\
                 选「关闭」则所有过渡直接跳到位——对动态画面敏感的建议关闭。",
            )
            .font_size(ROW_DESC_SIZE)
            .foreground(kit::text_secondary())
            .text_wrapping(TextWrapping::Wrap)
            .into(),
        );
        motion_block.push(
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .keyed_children(
                    motions
                        .into_iter()
                        .enumerate()
                        .map(|(i, v)| KeyedView::new(i as u64, v)),
                ).into(),
        );
        rows_look.push(
            StackPanel::new()
                .spacing(10.0)
                .keyed_children(
                    motion_block
                        .into_iter()
                        .enumerate()
                        .map(|(i, v)| KeyedView::new(i as u64, v)),
                ).into(),
        );
    }
    // ---- 字体：字体族下拉 + 字号滑块 ----
    //
    // 两者都**直接写 `prefs::font`**，不像别的设置项那样走 `settings_ui` 的回调参数
    // —— 那张参数表已经 16 项，每加一条要动 `app.rs` 的调用点；而 `font::save()` 自己
    // 会写盘并 `set_font_scale` 推给 reactor，重渲染由设置页本身的 state 驱动。
    //
    // 为什么这**不是**"另开一个字体窗口"（材质/圆角那种）：字体是**阅读体验**，改完
    // 必须立刻在**当前这一页**看到效果才成立。藏进二级窗口的话，用户关掉窗口才发现
    // 字号变大了，得反复开关才敢确认 —— 这也是弹幕字号当初就该留在本页的原因。
    {
        // 字体族下拉。第 0 项是「默认（微软雅黑）」，其余是本机已装字体。
        // `choices()` 内部触发 DirectWrite 枚举（本页唯一一次，之后走 OnceLock）。
        let family_labels = choices();
        let family_now = choice_index(family().as_deref());
        rows_look.push(row(
            "字体",
            "默认微软雅黑。想换就选本机已装的字体；挑一个缺字的也没关系，\
             系统会自动回退到别的字体补上那些字。",
            ComboBox::new()
                .corner_radius(CARD_RADIUS)
                .items_source(family_labels.iter().map(String::as_str))
                .selected_index(family_now)
                .on_selection_changed({
                    // 同画质/音质下拉：值没变也会收到 SelectionChanged，
                    // 不判值就会每次挂载都写一次盘。
                    let current = family_now;
                    move |i: Option<usize>| {
                        let Some(i) = i else { return };
                        let picked = choice_family(i);
                        if choice_index(picked.as_deref()) != current {
                            set_family(picked);
                            save();
                            // ⚠️ 必须借道广播：换字体**不会**改任何组件的声明属性，已经
                            // 存在的 `TextBlock` 仍带着上一个字体族。要让全站重新 `view()`
                            //（每个 TextBlock 重建、带上新族），唯一现成的唤醒链就是
                            // `appearance` 那条，见 `request_redraw`。将来 reactor 若提供
                            // 字体族变更通知，就该换成它，而不是继续借道。
                            request_redraw();
                        }
                    }
                })
                .horizontal_alignment(HorizontalAlignment::Stretch),
        ));

        // 字号滑块（块式，宽度要放下整条轨道，所以不走 `row()` 的 CONTROL_W 列）。
        //
        // ⚠️ **两条 Grid 规则，缺一条就整个控件消失**（都踩过）：
        //
        // 1. **不能放横向 StackPanel**。横向 StackPanel 给子元素**无限宽**，
        //    `horizontal_alignment(Stretch)` 在里面是**无效的** —— 滑块会按 desired
        //    size 缩成 thumb 那么大。本文件 `row()` 的注释记的就是同一个坑（旧版
        //    「重新测速」按钮的 `Right` 对齐也因此没生效）。
        //
        // 2. **每个子元素都必须写 `.grid_column(n)`**。`Grid` 是按 `grid_column`
        //    **属性**分列的，**不是**按 `children()` 里的顺序！漏写就全落在第 0 列
        //    互相叠着；第 0 列是 `Auto`（宽度=内容），于是后面两列被那个最窄的内容
        //    挤成 **0 宽** —— 症状是"只看得见第一个元素，别的都消失了"，而不是
        //    "布局歪了"。实测就是这条：像素量出来整条带 1013 DIP 里只有 22 DIP 有内容。
        //
        //    这条同样写在 `row()` 的注释里（"附加属性只能挂在控件 builder 上"）：
        //    `children()` 返回 `View`，而 `View` 上没有 `grid_column`，所以每个子元素
        //    还得包一层控件来承载。
        let pct = scale_label(scale());
        let scale_now = scale();
        let mut scale_block: Vec<View> = Vec::with_capacity(3);
        scale_block.push(
            kit::text_block(format!("字号（当前 {pct}）"))
                .font_size(ROW_LABEL_SIZE)
                .foreground(kit::text_primary())
                .into(),
        );
        scale_block.push(
            kit::caption(
                "同时缩放全站文字（弹幕除外，弹幕有自己的样式设置）。\
                          评论区、简介区这类按字号手算的固定布局会同步跟着变长，\
                          所以放大后左列的视频区会相应变小。",
            )
                .font_size(ROW_DESC_SIZE)
                .foreground(kit::text_secondary())
                .text_wrapping(TextWrapping::Wrap)
                .into(),
        );
        scale_block.push(
            Grid::new()
                .columns([GridLength::Auto, GridLength::Star(1.0), GridLength::Auto])
                .column_spacing(12.0)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    // 每个子元素都包一层 `Border`：附加属性（`grid_column`）只能挂在
                    // 控件 builder 上，而 `children()` 里给的是 `View`。
                    Border::new().grid_column(0).content({
                        let small: View = kit::caption("A")
                            .font_size(ROW_DESC_SIZE)
                            .into();
                        small
                    }),
                    // range 用**百分比**（75~160）而不是档位号：`SmallChange` 是按
                    // range 的绝对量走的，用档位号时 WinUI 默认取 `range/10`（3.4%），
                    // 与"一档 2.5%"不同步 —— 鼠标和键盘落在不同的值上，看起来像控件
                    // 有 bug。用百分比之后 `small_change(2.5)` 就是"方向键一下 2.5%"，
                    // 与鼠标拖一格完全同步。
                    Border::new()
                        .grid_column(1)
                        .content(
                            Slider::new()
                                // 方法名是 `minimum` / `maximum` / `step_frequency`，没有
                                // `min` / `max` / `step`；写错的名字在这一层是编译错误。
                                .minimum(SCALE_MIN * 100.0)
                                .maximum(SCALE_MAX * 100.0)
                                // 2.5 = 2.5%：方向键 / 滚轮一档，与鼠标拖动一格同量。
                                // ⚠️ 新版 `Slider` 没有 `small_change`（方向键步长
                                // 不可定制，退回系统默认）。
                                // PageUp/PageDown 一大步（10%）。
                                // ⚠️ 新版 `Slider` 没有 large_change（大步长退回系统默认）。
                                .step_frequency(SCALE_KEY_STEP * 100.0)
                                .is_thumb_tool_tip_enabled(true)
                                .value(scale_now * 100.0)
                                .on_value_changed({
                                    // 判值同理：`Slider::value` 是受控属性，回写会再送一次。
                                    // 比较的对象是"**换算回档位**后的当前值"，而不是裸的
                                    // `current`：滑块送来的是浮点（`110.00000000000001`
                                    // 这类），不换算就会判成"值变了" → 拖一次写一次盘。
                                let current = step_from_scale(scale_now);
                                    move |v: f64| {
                                        let step = step_from_pct(v);
                                    let now = step_from_scale(scale());
                                        if step != current && step != now {
                                        set_scale(scale_from_step(step));
                                            save();
                                            // 同换字体：`set_font_scale` 只改全局原子，
                                            // **不会**把新字号推给已经存在的控件（它们
                                            // 构造时声明的是旧字号）。必须重渲染，否则滑块
                                            // 动了、文字纹丝不动 —— 而那个现象与"滑块坏了"
                                            // 无法区分。
                                            request_redraw();
                                        }
                                    }
                                })
                                .horizontal_alignment(HorizontalAlignment::Stretch),
                        ),
                    Border::new().grid_column(2).content({
                        let large: View = kit::body_strong("A")
                            .font_size(ROW_LABEL_SIZE * 1.6)
                            .foreground(kit::text_primary())
                            .into();
                        large
                    }),
                )).into(),
        );
        rows_look.push(
            StackPanel::new()
                .spacing(10.0)
                .keyed_children(
                    scale_block
                        .into_iter()
                        .enumerate()
                        .map(|(i, v)| KeyedView::new(i as u64, v)),
                ).into(),
        );

        // 「恢复默认」：只在这两个值真的偏离默认时才出现。
        //
        // 为什么要条件显示而不是常驻一个灰按钮：默认字体是"系统自带、几乎没人要改"，
        // 所以「字体=默认、字号=100%」是绝大多数用户的终点。常驻一颗可按的按钮会
        // 让人以为"我该去按一下"，反而把默认状态变成一个待办。
        // 与「线路」的 `needs_reset` 同一套判断。
        if !is_default() {
            rows_look.push(row_button(
                "恢复字体默认",
                "字体回到微软雅黑、字号回到 100%。不影响弹幕样式与外观设置。",
                "恢复默认",
                {
                    move || {
                        reset();
                        request_redraw();
                    }
                },
            ));
        }
    }
    // 外观：一行摘要 + 子页面入口。
    //
    // 材质有六种、外加两个滑块和一组圆角胶囊，全铺在设置页里会把这一页撑得更长，
    // 也放不下拖动滑块时需要的实时预览——所以只留摘要，细节在独立窗口里。
    rows_look.push(row_button(
        "外观与材质",
        &format!("当前：{}", current_appearance.summary()),
        "打开外观设置",
        move || on_open_appearance(),
    ));
    // 注：性能诊断浮层开关**不在这里**——它是排查工具，归「诊断与关于」组。
    // 同一"外观"概念原先散在两处（本页 2 行 + 外观窗口 6 种材质），把诊断开关
    // 混进"外观与个性化"只会让这一组的名实不符。

    // ===================== 5. 内容与推荐 =====================
    let mut rows_feed: Vec<View> = Vec::new();
    // 标签**不复用** `feed_mode::options()` 的文案：那两份标签是「web 推荐 /
    // APP 推荐」，等于把接口名摆给用户看（`web`/`APP` 是实现语言）。
    // 按下标改写成用户语言——下标与 `prefs/feed_mode.rs` 的枚举顺序一致；
    // 将来加第三路时自动回落到 prefs 给的标签，不会因为下标对不上而错行。
    let fm_labels: Vec<String> = options()
        .iter()
        .enumerate()
        .map(|(i, (_, label))| match i {
            0 => "网页版".to_string(),
            1 => "移动端".to_string(),
            2 => "两者一起用".to_string(),
            _ => (*label).to_string(),
        })
        .collect();
    rows_feed.push(row(
        "首页推荐内容来源",
        "两套推荐结果内容不同。「两者一起用」会把两路各拉一份、按稿件去重后交错混排\
         ——每一屏都有两种来源的内容，而不是先看一屏网页版再看一屏移动端。\
         切换后在首页刷新时生效。",
        ComboBox::new()
            .corner_radius(CARD_RADIUS)
            .items_source(fm_labels)
            .selected_index(feed_mode as usize)
            .on_selection_changed({
                // ⚠️ 防重入死循环（同画质/音质下拉）：值没变也会收到
                // SelectionChanged；不判值的话，每次挂载都会走 `feed_mode::save_u8`
                // （同步写盘）再 bump cdn_version 触发整页重渲染。
                let cb = on_feed_mode.clone();
                let current = feed_mode;
                move |i: Option<usize>| {
                    if let Some(i) = i {
                        if i as u8 != current {
                            cb(i as u8);
                        }
                    }
                }
            })
            .horizontal_alignment(HorizontalAlignment::Stretch),
    ));

    // ===================== 6. 网络与线路 =====================
    let mut rows_net: Vec<View> = Vec::new();
    // 后台测量线程（幂等）：进这一页就开始测/复测，两种模式都要——自适应靠它
    // 选路，手动模式靠它给列表填真实速度/延迟（用户截图里那一片 `-` 就是这个
    // 缺口的表象）。
    net_adaptive::ensure_worker();
    // ---- 选路方式：**模式选择**（自适应 / 手动指定），不是"在一堆节点里勾一个" ----
    //
    // 为什么必须是"模式"而不是列表里的一个条目（用户产品决定）：把"自适应"和
    // 一堆具体节点并列成同一个勾选列表，用户会以为"勾了自适应 = 挑了某条线路"，
    // 而它其实什么都不代表（用户原话："它是不确定的"）。做成二选一之后语义清楚：
    // 自适应 = 交给软件挑；手动 = 自己指定。自适应**不参与测速、不参与排序**。
    //
    // 默认自适应（新用户 + `default` 老配置迁移），迁移规则见 `api/cdn.rs` 的
    // `legacy_mode_from`：用户亲手指定的具体线路一律保持手动。
    let mode_now = cdn::mode();
    let manual_mode = mode_now == cdn::Mode::Manual;
    rows_net.push(combo_row(
        "选路方式",
        cdn::Mode::Auto.explain(),
        ROUTE_MODE_OPTIONS,
        mode_now,
        {
            // 本页拿不到新的回调形参（`settings_ui` 的签名由 app.rs 固定），模式
            // 切换复用既有的"选中名单"通道：入参由 `cdn::mode_selection_input`
            // 生成——**与诊断浮层那颗切换按钮用的是同一个映射**（那里直接调
            // `cdn::switch_mode`），所以两处永远读到同一个真源（模式文件 +
            // `cdn.json`），本页也不另存模式状态。
            let cb = on_multi_select.clone();
            move |m: cdn::Mode| cb(cdn::mode_selection_input(m))
        },
    ));
    // 当前选择摘要：勾选发生在下面 19 行的列表里，用户滚上去就看不见自己选了什么。
    // 这一行是**本拍真实的名单**（`cdn::current_names()`，与下面各行 `is_checked`
    // 同源同拍），不是上一次的缓存值。
    //
    // 名称 → 用户语言的映射全部收敛在 [`cdn_display_name`] 里（它按选路名分
    // 内置枚举 / `custom` / `node:<host>` 三种分支）。这里只剩一处例外：自定义
    // 节点必须**带上 host**——它是这种选路唯一的标识。区域节点不用带：可读标签
    // （"上海 · 电信 01-01"）已经是它的标识。
    let route_label = |n: &str| -> String {
        if n == cdn::CUSTOM_NAME {
            match cdn::custom_host() {
                Some(host) => format!("自定义节点（{host}）"),
                None => "自定义节点".to_string(),
            }
        } else {
            cdn_display_name(n)
        }
    };
    let chosen_names = if manual_mode {
        // 手动模式的"已选名单"= 用户的勾选（**读原始名单**，不经过自适应展开）
        cdn::manual_names()
    } else {
        // 自适应模式：本页只做**只读展示**，不在这里调 `cdn::current_names()`。
        // 那条路径会触发"开播前种子探测"（最长 4s 的并行测速）——它属于开播
        // 路径，落在设置页渲染上就是一次毫无意义的界面卡顿。
        Vec::new()
    };
    let chosen_desc = chosen_names
        .iter()
        .map(|n| route_label(n))
        .collect::<Vec<_>>()
        .join("、");
    if manual_mode {
        rows_net.push(hint(format!(
            "手动模式：当前已选 {} / {} 条：{}。勾多条表示「允许软件在这几条里挑最快的一条」，不是锁定某一条。",
            chosen_names.len(),
            cdn::MAX_CDN,
            if chosen_desc.is_empty() { "—".to_string() } else { chosen_desc }
        )));
    } else {
        // 自适应：**只读**展示"它替我选了哪条、为什么"。少了这一块，用户在自动
        // 模式下看到的是一个"什么都没选"的页面——那正是他抱怨的"分不清你实际
        // 用的是好还是坏"。
        rows_net.push(hint(
            "自适应正在替你选线路：软件在后台持续实测各条线路，按「速度 + 延迟」打分挑最好的那条。\
             播放中不会测速（不抢带宽），只在暂停、空闲、以及下次开播前自动复测——所以「换线路」\
             会在下一次开播时生效，不会打断你正在看的这一段。你不需要懂这些。",
        ));
        rows_net.push(hint(format!(
            "当前状态：{}",
            net_adaptive::settings_summary()
        )));
        for alt in net_adaptive::settings_alternatives(2) {
            rows_net.push(hint(alt));
        }
        rows_net.push(hint(format!(
            "评分口径：{}",
            net_adaptive::score_formula_text()
        )));
        rows_net.push(hint(format!(
            "探测时机：{}",
            net_adaptive::probe_policy_text()
        )));
        if let Some(host) = cdn::custom_host() {
            // 自定义节点在自适应模式下**不生效**但仍在磁盘上：必须说清楚，否则
            // 用户会以为"我填的节点在跑"（见 api/cdn.rs 的模式与名单分离）。
            rows_net.push(hint(format!(
                "已保存的自定义节点（{host}）在自适应模式下不生效；切到「手动指定」即可恢复使用。"
            )));
        }
    }
    // 勾选已达上限：再勾一条会被**静默拨回**（`is_checked` 是受控属性，回调算出的
    // 名单超上限时与原来一样，下一拍声明的仍是未勾选）。一句明确的说明代替"点了没
    // 反应"——这是本页唯一会"看似无效"的交互，必须解释。
    if manual_mode && chosen_names.len() >= cdn::MAX_CDN {
        rows_net.push(note_bar(format!(
            "已选满 {} 条。要换线路，请先取消其中一条的勾选。",
            cdn::MAX_CDN
        )));
    }
    // 测速行：按钮（进入页面自动测速一次，可手动重测）。
    // 右对齐由 `row` 的 Grid 列保证——旧版放在横向 StackPanel 里，
    // 子元素拿到无限宽，`Right` 对齐根本无从生效。
    //
    // 测速进行中额外挂一颗 `ProgressRing`：旧版只把按钮文案改成"测速中…"，20 行
    // 测速值同时停在旧值上，用户看不出"到底有没有在测"。`ProgressRing` 的
    // width/height 必须显式给（模板不提供默认尺寸，不给会得不到可见的环）。
    let test_control: View = {
        let mut items: Vec<View> = Vec::with_capacity(2);
        if testing {
            items.push(
                ProgressRing::new()
                    .is_active(true)
                    .is_indeterminate(true)
                    // ⚠️ 新版 `ProgressRing` 没有 `foreground`
                    .width(20.0)
                    .height(20.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .into(),
            );
        }
        items.push(
            Button::new()
                .is_enabled(!testing)
                .on_click(on_test)
                .corner_radius(CARD_RADIUS)
                .padding(Thickness::new(12.0, 5.0, 12.0, 5.0))
                .content(if testing {
                    "测速中…"
                } else {
                    "重新测速"
                })
                .into(),
        );
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .horizontal_alignment(HorizontalAlignment::Right)
            .keyed_children(
                items
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| KeyedView::new(i as u64, v)),
            )
            .into()
    };
    // ---- 手动模式：线路测速 + 线路列表（自适应模式下整块不渲染）----
    //
    // 自适应**不参与测速、不参与排序**（用户产品决定：它是不确定的，测它没有
    // 意义），所以"线路测速"按钮只在手动模式下出现；线路列表同理——由
    // [`ordered_cdn_entries`] 在自适应模式下返回**空表**实现（列表的数据源为空，
    // 一行都不会渲染），而不是把 19 行建出来再藏起来。
    if manual_mode {
        rows_net.push(row(
            "线路测速",
            if testing {
                "正在测速…结果会在下面每一行显示（视 / 音分开）。"
            } else {
                "进入本页时已自动测一次，可随时重测。后台也会持续复测并给出速度与延迟。"
            },
            test_control,
        ));
    }
    // 已选 CDN 名单：每行都要拿它判断选中态、并作为"点击后"的基线。原先每行都在
    // 闭包里 clone 一份 `Vec<String>`（20 行 = 每帧 20 次深拷贝），改用 Rc 共享
    // （行闭包只多一次引用计数；UI 单线程，Callback 也没有 Send 约束）。
    // 上面那行"当前已选"摘要已经取过一次同样的名单，这里直接接管它，不再查第二遍。
    let selected_names = Rc::new(chosen_names);
    // **按实测评分排序**（而不是固定顺序）：用户分不清 ali / hw / 08c 的差别，那就
    // 让列表顺序本身替他回答"哪个好"——测得快的排前面。排序口径见
    // [`ordered_cdn_entries`]（引擎实测优先，其次手动测速吞吐，都没测得排最后）。
    for cdn_entry in ordered_cdn_entries(manual_mode) {
        // 多选：已选列表包含即选中（最多 MAX_CDN 个）。
        // 比较走 `as_str()`：`contains(&cdn.name.to_string())` 会为一次短字符串
        // 比较每行每帧分配一个 String。
        let selected = selected_names.iter().any(|n| n.as_str() == cdn_entry.name);
        // 右侧实测值：**点测成绩**（视/音 + 测出的时间），未测就明写"未测 · 点
        // 「重新测速」"。旧版这里一律显示 `-`——用户的原话是"让用户选，却不给他
        // 任何依据"；后来又混进过引擎评分（两套口径打架，见 `cdn_row_metrics`）。
        let metric = cdn_row_metrics(cdn_entry.name);
        let on_multi_select = on_multi_select.clone();
        // 名称下方一行：节点标识（`cdn_node_ident`），没有就只显示名称。
        let mut name_texts: Vec<View> = Vec::with_capacity(2);
        name_texts.push(
            kit::text_block(cdn_display_name(cdn_entry.name))
                .font_size(ROW_LABEL_SIZE)
                .foreground(kit::text_primary())
                .text_wrapping(TextWrapping::Wrap)
                .into(),
        );
        if let Some(ident) = cdn_node_ident(cdn_entry.name) {
            name_texts.push(
                kit::caption(ident)
                    .font_size(ROW_DESC_SIZE)
                    .foreground(kit::text_secondary())
                    .text_wrapping(TextWrapping::Wrap)
                    .into(),
            );
        }
        rows_net.push(
            // 整行是一个**真 `CheckBox`**（内容 = 名称 + 节点标识；测速结果并排
            // 在外层 `Grid` 的第二列），而不是 `Border + on_tapped` 里塞一个
            // "☑"/"☐" 文本。
            //
            // 旧写法有三个问题：
            //  1. "☑"/"☐" 是自己画的两颗字符，不是控件：没有 hover、没有按下反馈、
            //     键盘 Tab 走不到、读屏软件也读不出"这是一个多选"（UIA 里那行只是
            //     一段文字）。字体缺这两个码位时还会直接变成方框。
            //  2. 选中态与"这一行可点"两件事只能靠背景色差传达，与设置页里其它
            //     行的形态混在一起。
            //  3. 点击目标只有 hover 之外的隐性提示，用户得先点一下才知道能点。
            // `CheckBox` 自带方框、勾、hover / 按下 / 焦点框、空格键切换与 UIA
            // `TogglePattern`；整行的可点区域也由它负责（内容区本身就是控件的一部分，
            // 点文字也能勾上，不需要再让 `Border` 转发点击）。
            //
            // `IsChecked` 是**受控属性**（`feedback = IsCheckedChanged`）：每拍都
            // 必须声明当前值，用户改完再由回调写回 state 重渲染，否则会被拨回旧值。
            //
            // 测速结果放在**外层 Grid 的第二列**（STAR + Auto）：横向 StackPanel
            // 给的是无限宽，右对齐无效，旧版那行测速文字因此永远紧跟名称、不对齐。
            Grid::new()
                .columns([GridLength::Star(1.0), GridLength::Auto])
                .column_spacing(12.0)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    CheckBox::new()
                        .is_checked(selected)
                        .on_is_checked_changed({
                            // 切换选中态：勾上→追加；取消→移除。
                            // `base` 是**本拍渲染时的**已选名单（与旧实现一致：那份名单就是
                            // 这一拍所有复选框 `is_checked` 的来源，回调里重读实时名单反而会
                            // 与屏幕上看到的状态不一致）。闭包内克隆，`on_is_checked_changed`
                            // 要求 `Fn`，不能捕获可变状态。
                            let base = Rc::clone(&selected_names);
                            // 命中名字用 `&'static str`（CDN_LIST 里的常量），点击时才分配 String
                            let name = cdn_entry.name;
                            // ⚠️ 迁移：新版 `on_is_checked_changed` 的载荷是
                            // `Option<bool>`（旧版是裸 `bool`）。
                            move |checked: Option<bool>| {
                                let mut cur = (*base).clone();
                                if checked == Some(true) {
                                    if !cur.iter().any(|n| n.as_str() == name) && cur.len() < cdn::MAX_CDN {
                                        cur.push(name.to_string());
                                    }
                                } else if let Some(pos) = cur.iter().position(|n| n.as_str() == name) {
                                    cur.remove(pos);
                                }
                                // 超上限（`MAX_CDN`）时 `cur` 与原来一样：照样送出去，让上层
                                // 走一次"值没变"的保存路径并触发重渲染——下一拍声明的
                                // `is_checked` 仍是 false，勾会被拨回去，用户看到的是"点了没
                                // 生效"而不是"勾上了却没保存"。
                                on_multi_select(cur);
                            }
                        })
                        .grid_column(0)
                        .content(
                            StackPanel::new()
                                .spacing(2.0)
                                .keyed_children(
                                    name_texts
                                        .into_iter()
                                        .enumerate()
                                        .map(|(i, v)| KeyedView::new(i as u64, v)),
                                ),
                        ),
                    kit::text_block(metric)
                        .font_size(ROW_DESC_SIZE)
                        .foreground(kit::text_secondary())
                        .vertical_alignment(VerticalAlignment::Center)
                        .grid_column(1),
                )).into(),
        );
    }

    // ---- 区域节点：第二层选路（手动指定地区/运营商节点）----
    //
    // 整张节点表**不铺成 362 行**：本页每次重渲染都会重建整棵树（改任何设置都
    // 重绘一次），几百个 `CheckBox` 的建树开销直接落在最常用的一页上。改由一颗
    // `ComboBox` 承载全部节点——原生弹层自带滚动与虚拟化，宽度也只占控件列。
    //
    // 「先选地区、再选该地区的节点」在无状态的前提下做不到（第二步的候选取决于
    // 第一步的选择，而本页没有跨拍 state，见文件头），地区因此编进**每条标签的
    // 前缀**："上海 · 电信 01-01"。列表按地区定序（`flat_items` 已排序），滚动
    // 时按地区成段排列。
    let node_items = cdn_nodes::flat_items(); // (地区, host, 短标签)，按地区定序（Arc，零拷贝）
    let node_table_version = cdn_nodes::updated_ms();
    // 节点标签带上**实测值**（"看不懂技术也能看出哪个好"）：测过的节点显示
    // "· 12.3 MB/s 28ms"，其中实测最快的那条加 `★ 实测最快` 前缀。
    // 节点表有 362 条，**不按分数重排**（那会把"按地区成段"的可浏览性毁掉）；
    // 排序按实测分只用在上面 19 条内置线路上（那里条目少、可排序）。
    // 构造本身见下方 `NODE_DDL_CACHE`（按表版本 + 实测代际记忆化）。
    let node_labels: Rc<Vec<String>> = node_dropdown_labels(&node_items, node_table_version);
    // 地区数：`flat_items` 已按地区成组展开（同地区连续），数"相邻地区变化"即可——
    // 不必再 clone 一整份表去问 `sorted_regions()` 的长度。
    let region_count = {
        let mut count = 0usize;
        let mut last: Option<&str> = None;
        for (region, _, _) in node_items.iter() {
            if last != Some(region.as_str()) {
                count += 1;
                last = Some(region.as_str());
            }
        }
        count
    };
    // 回调只按下标取 host，不 clone 整份列表（362 条）：Rc 共享一份。
    let node_hosts: Rc<Vec<String>> =
        Rc::new(node_items.iter().map(|(_, host, _)| host.clone()).collect());
    // 当前选中的区域节点：**读独立槽**（`cdn::selected_node_host`）。
    //
    // ⚠️ 不能像旧实现那样从 `selected_names` 里找 `node:` 前缀 —— 节点已经不混在
    // 枚举名单里了，从名单里找永远找不到，这正是"选了却显示不出来"的直接原因。
    let sel_node_host: Option<String> = cdn::selected_node_host();
    let sel_node_idx = sel_node_host
        .as_deref()
        .and_then(|host| node_items.iter().position(|(_, h, _)| h == host));
    let node_desc = if node_items.is_empty() {
        "本地还没有节点表，先点下面的「更新节点列表」。".to_string()
    } else {
        format!(
            "从 {region_count} 个地区里挑一个节点（共 {} 个，按地区排序；带速度的是已测过的）。\
             选中的节点会**自动并入候选池**，与上方勾选一起竞优 —— 不改变上方的选择，\
             也不切换选路模式（上方选自适应或手动都一样）；点「清除节点」可退出。",
            node_items.len()
        )
    };
    let node_combo = ComboBox::new()
            .corner_radius(CARD_RADIUS)
            .items_source(node_labels.iter().cloned())
            .selected_index(sel_node_idx)
            .placeholder_text(if node_items.is_empty() {
                "节点表未获取"
            } else {
                "选择一个节点…"
            })
            .is_enabled(!node_items.is_empty())
            .on_selection_changed({
                // ⚠️ 防重入（同本页其它下拉）：`put_SelectedIndex` 会触发**真实的**
                // SelectionChanged（值没变也触发）。这里比其它几处更要命——回调体
                // 是"换掉整条选路并落盘"，每次挂载白跑一次就会把用户的选择重写一遍。
                // 当前正走的就是这一个节点 → 忽略。
                let hosts = Rc::clone(&node_hosts);
                let current = sel_node_host.clone();
                move |i: Option<usize>| {
                    let Some(host) = i.and_then(|i| hosts.get(i)) else {
                        return;
                    };
                    if current.as_deref() == Some(host.as_str()) {
                        return;
                    }
                    // 区域节点走**独立槽**：只挂上这一个节点，**不动**枚举名单、
                    // **不切**选路模式（用户原话："也许不需要联动吧……上面选择自动
                    // 也可以，选择手动也可以，无所谓的了"）。
                    // 它会由 `cdn::current_names()` 自动并进候选池，与上面那几条
                    // 一起参与实测竞优。
                    cdn::select_node(Some(host));
                    request_redraw();
                }
            })
            .horizontal_alignment(HorizontalAlignment::Stretch);
    // 「清除节点」：ComboBox 没有"空选项"，没有它用户一旦选了节点就再也退不出来。
    let node_picker = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .children((
            node_combo,
            Button::new()
                .corner_radius(CARD_RADIUS)
                .padding(Thickness::new(12.0, 5.0, 12.0, 5.0))
                .content("清除节点")
                .is_enabled(sel_node_host.is_some())
                .on_click(|| {
                    // 只清独立槽 → 它不再参与候选池；枚举选择与选路模式都不动。
                    cdn::select_node(None);
                    request_redraw();
                }),
        ));
    rows_net.push(row("从节点列表选择", &node_desc, node_picker));
    // ---- 节点全量测速（后台扫描，不占用户等待时间）----
    //
    // 为什么不是"用户选哪个地区就测哪个"：那会矮子里拔将军（见 `node_speed`
    // 模块头）。这里全量扫一遍、逐条落盘，用户不必守着；重测只针对最快区域
    // + 本机所在地区。
    let (scan_done, scan_total, scan_running) = node_speed::scan_progress();
    let measured_count = node_speed::measured_count();
    let failed_count = node_speed::failure_count();
    let local = node_speed::local_region();
    let scan_desc = if scan_running {
        format!(
            "正在后台测速：{scan_done}/{scan_total}（已出成绩 {measured_count} 条）。\
             可以离开本页，测速继续跑；每条测完立即保存。"
        )
    } else if measured_count == 0 {
        "还没测过。点右侧按钮开始：几百个节点在后台逐个测，你不用等，测完自动生效。".to_string()
    } else {
        let local_note = local
            .as_deref()
            .map(|r| format!("；你所在地区：{r}"))
            .unwrap_or_default();
        format!(
            "已测出 {measured_count} 个节点的速度{local_note}。另有 {failed_count} 条不可用\
             （节点下拉里标了具体原因：超时 / HTTP 错误 / 连接失败）。\
             重测只针对「最快区域 + 你所在地区」，不会每次都全量重来。"
        )
    };
    let scan_btn_label = if scan_running { "正在测速…" } else { "开始测速" };
    rows_net.push(row(
        "节点测速",
        &scan_desc,
        Button::new()
            .corner_radius(CARD_RADIUS)
            .padding(Thickness::new(12.0, 5.0, 12.0, 5.0))
            .content(scan_btn_label)
            .is_enabled(!scan_running && !node_items.is_empty())
            .on_click(move || {
                // 后台线程负责整轮扫描；这里只负责起链与一次重绘。
                // 进度靠"再次进入本页 / 再点一次"刷新（后台线程无法唤醒 UI，
                // 见 `request_redraw` 的 ⚠️）。
                if node_speed::start_scan(None) {
                    request_redraw();
                }
            }),
    ));
    // 区域速度排名（前三）：直接回答"哪个区域最快、离我多近"。
    let ranking = node_speed::region_ranking();
    if !ranking.is_empty() {
        let top: Vec<String> = ranking
            .iter()
            .take(3)
            .map(|r| {
                let tail = if local.as_deref() == Some(r.region.as_str()) {
                    "你的地区".to_string()
                } else {
                    format!("已测 {}/{}", r.measured, r.total)
                };
                format!(
                    "{}（最快 {}，{tail}）",
                    r.region,
                    net_adaptive::fmt_mbps(r.best_mbps)
                )
            })
            .collect();
        rows_net.push(row(
            "最快区域",
            "按区域实测最快速度排序（取前三）。全量测完后，这里就是「从哪条线路走最快」的直接答案。",
            kit::text_block(top.join("　|　"))
                .font_size(12.0)
                .foreground(kit::text_secondary()),
        ));
    }
    // ---- 节点表的刷新入口 ----
    //
    // 文案里的"更新完成后点一次本按钮"是真话而不是托词：后台线程没有唤醒 UI 的
    // 通道（见 `request_redraw` 的 ⚠️），本页无从被动得知刷新结束；而每一次点击
    // 都会重绘一次（见 `start_node_refresh`），所以"再点一下"就是拿到新表的路径。
    let refreshing = NODE_REFRESH_IN_FLIGHT.load(Ordering::Relaxed);
    let updated_ms = cdn_nodes::updated_ms();
    let table_desc = if refreshing {
        "正在后台更新节点表…更新完成后，点一次本按钮即可看到新数据。".to_string()
    } else if node_items.is_empty() {
        "本地还没有节点表（它只从网上的节点库拉取，不随程序内置）。点右侧按钮联网获取。"
            .to_string()
    } else {
        format!(
            "已获取 {region_count} 个地区 / {} 个节点 · {}。重新获取可拿到新上线的节点。",
            node_items.len(),
            if updated_ms == 0 {
                "获取时间未知".to_string()
            } else {
                format!("更新于 {}", fmt_age(updated_ms))
            }
        )
    };
    rows_net.push(row_button(
        "更新节点列表",
        &table_desc,
        if refreshing {
            "更新中…"
        } else if node_items.is_empty() {
            "获取"
        } else {
            "重新获取"
        },
        start_node_refresh,
    ));
    // ---- 自定义节点：生效时就是列表里的一条选中行 ----
    //
    // 这一行**恒定渲染**（而不是"生效才出现"）：`group()` 内部的行 key 是位置
    // 序号，插/删一行会让它后面每一行的 key 整体位移（一屏控件全部重建）——本页
    // 「重置线路选择」为此一直排在这组末尾。恒定的行 + 禁用态说明
    // （`row_button_enabled` 的既定做法："当前不适用时禁用 + 说明原因"）既没有
    // 位移问题，也让"这个能力存在、现在为什么按不了"一直可见。
    let custom_now = cdn::custom_host();
    let custom_title = match custom_now.as_deref() {
        // 可读标签优先（节点表里查得到就给"上海·电信 01-01"），查不到回落类别名：
        // 用户手填的 host 未必在节点表里，那也必须能看出"自定义节点正生效"
        Some(host) => format!(
            "{}（当前生效）",
            cdn_nodes::label_of(host).unwrap_or_else(|| "自定义节点".to_string())
        ),
        None => "自定义节点".to_string(),
    };
    let custom_desc = match custom_now.as_deref() {
        Some(host) => format!("自定义节点 · {host}。生效期间已取代勾选与节点列表的选择。"),
        None => "当前未使用（用下面的「手动输入节点」启用）。生效后会取代勾选与节点列表的选择。"
            .to_string(),
    };
    rows_net.push(row_button_enabled(
        &custom_title,
        &custom_desc,
        "清除",
        custom_now.is_some(),
        clear_custom_node,
    ));
    // ---- 手动输入节点 host（内置线路与节点表都不理想时的兜底）----
    //
    // 输入框的文本不落在"本拍的值"上：`on_text_changed` 只写 `MANUAL_INPUT`
    // （**不重绘**——逐字符重绘会重建整页，也会像 `window/live.rs:1595` 记的那样
    // 打断输入法组合），「应用」在点击时才读它。输入框自身的显示由 WinUI 负责。
    let manual_text = input_lock(&MANUAL_INPUT).clone();
    let manual_error = input_lock(&MANUAL_ERROR).clone();
    let manual_desc = match &manual_error {
        // 校验失败的原因放在**本行的说明**里，而不是 `kit::inline_error`：那是
        // "整块列表加载失败"用的页面级提示条（自带左右 16px 外边距与「重试」
        // 按钮），这里只是一个输入框的校验提示，属于这一行自己的说明文字。
        Some(reason) => format!("输入无效：{reason}"),
        None => match custom_now.as_deref() {
            Some(host) => format!("当前生效：{host}。改这里再点「应用」可换一个。"),
            None => {
                "填入 host 或完整 URL（带 http(s):// 时只取域名），点「应用」即生效。".to_string()
            }
        },
    };
    let manual_control = StackPanel::new()
        .spacing(8.0)
        // 输入框与按钮**竖排**：控件列固定 220px，横排留给输入框的宽度只剩
        // 150px 出头，一个 host（`upos-sz-mirrorcosov.bilivideo.com`）根本看不全。
        .children((
            TextBox::new()
                .text(manual_text.clone())
                .placeholder_text("cn-sh-ct-01-01.bilivideo.com")
                .on_text_changed({
                    let declared = manual_text.clone();
                    move |text: Rc<str>| {
                        // ⚠️ 受控属性回弹：`text` 每拍都声明，组件重建/属性回写会
                        // 再送一次**同值** TextChanged。值相同就什么都不做。
                        if text.as_ref() == declared.as_str() {
                            return;
                        }
                        // 文本一改，上一次的失败原因就不再对应当前内容了，清掉
                        // （不重绘：屏幕上那条会在下一次重绘时自然消失）
                        *input_lock(&MANUAL_ERROR) = None;
                        *input_lock(&MANUAL_INPUT) = text.to_string();
                    }
                })
                // 注：`TextBox` 在 reactor 里没有圆角入口（`winui.toml:391-433` 未
                // 声明 CornerRadius），这一格与同页其它控件一样是模板默认圆角。
                .horizontal_alignment(HorizontalAlignment::Stretch),
            Button::new()
                .on_click(apply_manual_input)
                .corner_radius(CARD_RADIUS)
                .padding(Thickness::new(12.0, 5.0, 12.0, 5.0))
                .horizontal_alignment(HorizontalAlignment::Right)
                .content("应用"),
        ));
    rows_net.push(row("手动输入节点", &manual_desc, manual_control));

    // 线路区收尾行：「我改乱了怎么回去」这条出路。
    //
    // 放在列表**之后**而不是之前：本行会在"禁用/可用"之间切换，而
    // `group()` 内部的行 key 是位置序号——放在列表前面，每次切换都会让后面 19 行
    // 的 key 整体位移一次（一屏复选框全部重建，而不是就地更新）。
    //
    // 启用条件 = "当前不是自适应"（手动模式 / 选了区域节点 / 自定义节点生效）：
    // 三种手动形态都能被这一颗按钮收回到自适应，不需要另立路径。回调走
    // `vec!["auto"]`（= 切模式，**不动**手动名单，见 `cdn::select_multi`）。
    let needs_reset = !cdn::is_auto() || selected_names.iter().any(|n| n != "default");
    rows_net.push(row_button_enabled(
        "回到自适应",
        if needs_reset {
            "改回「自适应（推荐）」：由软件自己挑当前最快、延迟最低的线路。\
             区域节点与自定义节点的选择也会一并取消（自定义 host 仍会保留在磁盘上）。"
        } else {
            "当前已是自适应，无需重置。"
        },
        "回到自适应",
        needs_reset,
        {
            let cb = on_multi_select.clone();
            move || cb(cdn::mode_selection_input(cdn::Mode::Auto))
        },
    ));

    // ===================== 7. 诊断与关于 =====================
    let mut rows_diag: Vec<View> = Vec::new();
    // ---- 关于本应用 ----
    rows_diag.push(sub_title("关于"));
    rows_diag.push(
        kit::text_block(format!("Bili-rs v{}", env!("CARGO_PKG_VERSION")))
            .font_size(ROW_LABEL_SIZE)
            .foreground(kit::text_primary())
            .into(),
    );
    rows_diag.push(hint(
        "第三方 B 站 Windows 桌面客户端，全部本地渲染。下面的诊断信息只在排查播放问题时才用得到，日常使用无需关心。",
    ));
    // ---- 诊断信息 ----
    rows_diag.push(sub_title("诊断信息"));
    // 当前生效的线路：名称（实际 host）。用户报"卡顿"时这几行是唯一能对上号的
    // 信息，因此保留在主视图之外但可见。
    //
    // host 必须走 `cdn::resolve_host`：它同时认识内置枚举 / `custom` /
    // `node:<host>` 三种选路；`find(n).host` 只认枚举，会把后两者显示成"不替换
    // host"（`find` 对未知名称回落到 `CDN_LIST[0]`，其 host 为空）——正是排查
    // 时最需要区分的情况。
    let route_value = if cdn::is_auto() {
        // 自适应模式：当前生效名单来自自适应（这里**不调 `current_names()`**，
        // 见上面"只读展示"的注释——那是开播路径，会触发种子探测）。
        format!(
            "自适应（推荐）· {}　/　候选链由自适应决定（官方直链保底）",
            net_adaptive::current_route_line()
        )
    } else {
        let route_desc = cdn::current_names()
            .iter()
            .map(|n| {
                let label = cdn_display_name(n);
                match cdn::resolve_host(n) {
                    // 内置枚举带上代号：用户报问题时靠它与 `CDN_LIST` 对上号
                    Some(host) if cdn::find(n).name == n => format!("{label}（{n} · {host}）"),
                    Some(host) => format!("{label}（{host}）"),
                    None => format!("{label}（跟随接口下发的地址）"),
                }
            })
            .collect::<Vec<_>>()
            .join("　/　");
        if route_desc.is_empty() {
            "—".to_string()
        } else {
            format!("手动指定 · {route_desc}")
        }
    };
    rows_diag.push(diag_line("视频线路", &route_value));
    // 社区标记的用户 ID 是排查社区片段功能问题时唯一可对照的标识，保留；服务器
    // 地址不保留——裸 URL 对用户没有任何可操作的用途，第三方站点名
    // （BilibiliSponsorBlock）已经说明了数据来自哪里。
    let sb_diag = if sb.user_id.is_empty() {
        "未生成用户 ID（首次启用社区片段跳过时才会生成）".to_string()
    } else {
        format!(
            "用户 ID {} · 数据来自 BilibiliSponsorBlock 社区服务器（第三方）",
            sb.user_id
        )
    };
    rows_diag.push(diag_line("社区片段标记", &sb_diag));
    // 风控状态：这是"我们到底被风控了多少次"的唯一答案。
    //
    // 为什么必须可观测：风控的伪装形态是 `code=0` + 空数据，不计数的话从日志和
    // 现象上都看不出发生过——用户只会说"有时候搜索结果是空的"，而我们无法判断
    // 那是接口变更、解析失败，还是风控。有了这三个数，至少能立刻区分。
    let risk = risk_control::diag();
    let mut risk_desc = format!(
        "本次运行触发 {} 次 · 已自动恢复 {} 次",
        risk.hits, risk.recoveries
    );
    if risk.has_vtoken {
        risk_desc.push_str(" · 通行令牌有效");
    }
    if risk.awaiting_challenge {
        risk_desc.push_str(" · 正在等待安全验证");
    } else if risk.hits > 0 && risk.recoveries == 0 {
        risk_desc.push_str(" · 尚无成功恢复");
    }
    rows_diag.push(diag_line("风控状态", &risk_desc));
    // 演练入口：直接打开验证窗口。
    //
    // 为什么需要它：真实风控（带 `v_voucher` 的伪装成功响应）**无法人为制造**，而
    // 恢复链路里的 WebView 部分（内核启动 / 消息桥注入 / postMessage 回传）一旦
    // 有问题，现象是"什么都没发生"——与"根本没触发风控"完全无法区分。于是这条
    // 关键路径在真实事件到来前始终是"从未运行"状态。
    //
    // 配合 `BILI_RISK_DRYRUN=1` 启动时，窗口里加载的是本地自测页（不连极验），
    // 用来确认管道本身是通的；不设该变量时点它会打开真实验证页（仍需真实风控
    // 才会走到，但可以先确认 WebView2 能起来、页面能加载）。
    rows_diag.push(row_button(
        "测试安全验证窗口",
        "打开风控验证窗口，确认 WebView2 与消息回传链路正常（配合 BILI_RISK_DRYRUN=1 可离线演练）。",
        "打开",
        {
            move || {
                request(
                    WindowRequest::RiskVerify {
                        challenge: RiskChallenge {
                            gt: "dry-run-gt".to_string(),
                            challenge: "dry-run-challenge".to_string(),
                            token: "dry-run-token".to_string(),
                        },
                    },
                );
            }
        },
    ));
    // 性能诊断浮层：原属「外观与个性化」，现归这里——它只服务于排查（**默认关**，
    // `Appearance::default().debug_overlay == false`），与"外观"没有关系。
    //
    // 它只决定"画不画"：播放窗口的 FPS / 流诊断采集照常跑，打开开关是立刻有
    // 读数的，不必等采集热起来。
    rows_diag.push(row_switch(
        "显示性能信息浮层",
        "在播放器角落显示帧率与播放流状态，排查卡顿 / 掉帧时打开（日常观看可关闭）。",
        current_appearance.debug_overlay,
        {
            let cb = on_debug_overlay.clone();
            cb
        },
    ));

    // ===================== 组装 =====================
    //
    // 顺序 = 用户改动频率：最常改的画质/音质在最上；只用于排查的线路与诊断在最下。
    // （旧顺序把"播放辅助"排在第二位，那是本页最重的一组——10 个下拉的片段细表
    // 挤在第二屏，把常用项全推到了下面。）
    let groups: Vec<View> = vec![
        group(
            "播放与画质",
            "打开视频时默认使用的清晰度与音质。",
            rows_play,
        ),
        group(
            "弹幕",
            "刷屏弹幕的合并（去重）：同一波里重复出现的相同/相似弹幕并成一条，并在文本后标出条数。",
            rows_dm,
        ),
        group(
            "外观与个性化",
            "主题色，以及窗口材质、透明度与圆角。",
            rows_look,
        ),
        group("内容与推荐", "首页推荐内容来自哪里。", rows_feed),
        group(
            "社区片段跳过",
            "用社区标记自动跳过赞助、广告、过场等片段（默认关闭；开启后会把当前视频的信息发送给第三方社区服务器）。",
            rows_assist,
        ),
        group(
            "网络与线路",
            "播放线路的选择与测速；也可以指定具体的地区节点或自定义 host（多数用户保持默认即可）。",
            rows_net,
        ),
        group(
            "诊断与关于",
            "版本信息，以及只有排查问题时才用得到的技术标识。",
            rows_diag,
        ),
    ];

    // 整页垂直滚动：**全页只有这一个 ScrollViewer**（旧版在页尾又套了一个
    // `height(440)` 的内层滚动条，滚轮滚到那儿会"卡"在内层，是典型的滚动陷阱；
    // 线路列表改为普通流式内容）。⚠️ 必须用 grid STAR 行约束高度：
    // vstack（StackPanel）主轴不拉伸 → scroll_viewer 高度=内容 → 永不滚动。
    // 迁移注：新库 ScrollViewer / StackPanel 均无 padding，内边距改由 Border 提供。
    let scroller = ScrollViewer::new()
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .grid_row(1)
        .content(
            Border::new()
                .padding(PAGE_PAD)
                // 内容列限宽（官方 Windows 设置页同款上限）。
                //
                // 用 `Stretch` 而不是 `Center`：`Center` 会让这层容器按**内容的
                // 期望宽度**收缩再居中，垂直 StackPanel 的期望宽度又取决于里面
                // 卡片的自然宽度——于是宽度随设置项文字长短浮动。`Stretch` +
                // `max_width` 的行为是确定的：宽度取可用宽与 1000 的较小值。
                .max_width(CONTENT_MAX_W)
                .content(
                    StackPanel::new()
                        .spacing(GROUP_GAP)
                        .keyed_children(
                            groups
                                .into_iter()
                                .enumerate()
                                .map(|(i, v)| KeyedView::new(i as u64, v)),
                        ),
                ),
        );

    // 页标题固定在滚动区之上（Auto 行 + STAR 行）：页面滚到线路列表深处时，
    // 仍能一眼看到自己在哪一页。
    //
    // 标题与内容列用**同一组** `padding` 与 `max_width`——两边不一致时，超宽窗口下
    // 标题会与卡片左边缘错开。
    Grid::new()
        .rows([GridLength::Auto, GridLength::Star(1.0)])
        .columns([GridLength::Star(1.0)])
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .children((
            Border::new()
                .grid_row(0)
                .padding(Thickness::new(PAGE_PAD, 16.0, PAGE_PAD, 8.0))
                .max_width(CONTENT_MAX_W)
                .content(
                    StackPanel::new().spacing(2.0).children((
                        kit::subtitle("设置").foreground(kit::text_primary()),
                        // 页面级说明：本页没有"保存"按钮，任何修改即时落盘。
                        // 不在这里写"重启生效"——本页所有设置都不需要重启。
                        kit::caption("所有修改立即保存。")
                            .font_size(ROW_DESC_SIZE)
                            .foreground(kit::text_secondary()),
                    )),
                ),
            scroller,
        )).into()
}

/// 关于页的一张卡片：与设置页的分组卡片同款（8px 圆角 + 常态描边 + `GROUP_PAD`
/// 内边距 + 撑满所在格子），只是不再带"组标题 + 分隔线"那一层——这里的卡片本身
/// 就是内容单元。
fn about_card(inner: impl Into<View>) -> View {
    Border::new()
        .corner_radius(CARD_RADIUS)
        .background(kit::card_bg())
        .border_brush(kit::card_border())
        .border_thickness(Thickness::uniform(1.0))
        .padding(GROUP_PAD)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(inner)
        .into()
}

/// 关于页的小节标题：与设置页分组标题同档（16px 半粗），不再另立字号。
/// 旧版这里用 18px BOLD、卡片名用 17px BOLD——同一个文件里三套标题层级。
fn section_title(text: impl Into<String> + AsRef<str>) -> View {
    kit::text_block(text)
        .font_size(GROUP_TITLE_SIZE)
        .font_weight(FontWeight::SEMI_BOLD)
        .foreground(kit::text_primary())
        .into()
}

/// 关于页（WinUI Gallery 的 About 形态）：
/// 大标题 + 版本 → 项目描述 → 技术栈卡片 → 支持方式（二维码占位）。
/// 纯渲染；返回回调由 app.rs 提供（回到设置页）。
///
/// 字号只取 `kit` 的 type-ramp 与 `GROUP_TITLE_SIZE`：旧版这一页散落了
/// 32 / 17 / 15 / 13.5 / 11.5 / 10 六种字号字面量，与设置页并排放像两个应用。
pub fn about_ui(on_back: impl Fn() + Clone + 'static) -> View {
    let version = env!("CARGO_PKG_VERSION");

    // ---- 技术栈卡片（名称 / 角色 / 一句说明）----
    let stack_items: [(&str, &str, &str); 6] = [
        (
            "Rust 2024",
            "核心语言",
            "内存安全 + 零成本抽象，全栈 Rust 实现",
        ),
        (
            "windows-reactor",
            "UI 框架",
            "React 风格声明式 WinUI 3（Fluent Design）",
        ),
        (
            "Erika",
            "播放内核",
            "wgpu/DXGI 渲染、FFmpeg 解码、弹幕 GPU 合成、libass 字幕",
        ),
        (
            "bpi-rs",
            "API 客户端",
            "B 站接口封装：WBI 签名、AppSigner、Cookie 会话",
        ),
        (
            "Tokio",
            "异步运行时",
            "服务层网络 IO（per-call runtime，UI 线程零阻塞）",
        ),
        (
            "Fluent Design",
            "视觉体系",
            "Mica/Acrylic 背景材质、深浅色主题跟随系统",
        ),
    ];
    let mut cards: Vec<View> = Vec::new();
    for (name, role, desc) in stack_items {
        cards.push(about_card(
            StackPanel::new().spacing(4.0).children((
                    kit::body_strong(name).foreground(kit::text_primary()),
                    kit::caption(role).foreground(kit::accent()),
                    kit::caption(desc)
                        .foreground(kit::text_secondary())
                        .text_wrapping(TextWrapping::Wrap),
                )),
        ));
    }

    // ---- 二维码占位（后续替换为真实图片 Image 即可）----
    let qr_slots: [(&str, &str); 4] = [
        ("微信收款码", "sponsor_wechat.png"),
        ("支付宝收款码", "sponsor_alipay.png"),
        ("微信群二维码", "group_wechat.png"),
        ("QQ 群二维码", "group_qq.png"),
    ];
    let mut qr_cards: Vec<View> = Vec::new();
    for (label, file_hint) in qr_slots {
        qr_cards.push(about_card(
            StackPanel::new()
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .children((
                    // 占位区：WinUI 没有 dashed 边框，用"低对比底色 + 常态描边 +
                    // 居中提示"表达"待补充"。
                    //
                    // 底色**必须走 kit**：旧实现写死 `Color{a:0x28,255,255,255}`
                    // （16% 白），深色主题下勉强能看见、浅色主题下是白底叠白块——
                    // 整块占位区直接消失，只剩中间一个"＋"和文件名。
                    Border::new()
                        .corner_radius(CARD_RADIUS)
                        .background(kit::card_bg_hover())
                        .border_brush(kit::card_border())
                        .border_thickness(Thickness::uniform(1.0))
                        .width(150.0)
                        .height(150.0)
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .vertical_alignment(VerticalAlignment::Center)
                        .content(StackPanel::new().spacing(4.0).children((
                                kit::subtitle("＋").foreground(kit::text_secondary()),
                                kit::caption(file_hint).foreground(kit::text_secondary()),
                        ))),
                    kit::body(label).foreground(kit::text_primary()),
                )),
        ));
    }

    ScrollViewer::new().content(
        Border::new()
            .padding(PAGE_PAD)
            // 与设置页同一条内容列限宽规则（超宽窗口下文字不横贯整屏）。
            .max_width(CONTENT_MAX_W)
            .content(
                StackPanel::new()
                    .spacing(GROUP_GAP)
                    .children((
                        // ---- 返回栏 ----
                        // 圆角与设置页的按钮统一（按钮模板默认 4px）。
                        Button::new()
                            .on_click(on_back)
                            .corner_radius(CARD_RADIUS)
                            .padding(Thickness::new(12.0, 5.0, 12.0, 5.0))
                            .content("返回设置"),
                        // ---- Hero：版本号内联在名字后 ----
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(10.0)
                            .children((
                                kit::title("Bili-rs").foreground(kit::text_primary()),
                                kit::body(format!("v{version}")).foreground(kit::accent()),
                            )),
                        kit::body(
                            "第三方 B 站 Windows 桌面客户端。原生 WinUI 3 外壳 + 原生播放内核：\
                             首页推荐流、视频详情、弹幕播放器、搜索、直播、扫码登录，\
                             全部本地渲染，无网页壳子。",
                        )
                        .foreground(kit::text_secondary())
                        .text_wrapping(TextWrapping::Wrap),
                        // ---- 技术栈 ----
                        section_title("技术栈"),
                        wrap_panel(cards),
                        // ---- 支持与交流 ----
                        StackPanel::new().spacing(2.0).children((
                            section_title("支持与交流"),
                            kit::caption("扫码支持开发者 / 加入交流群（二维码待补充）")
                                .foreground(kit::text_secondary()),
                        )),
                        wrap_panel(qr_cards),
                        // ---- 页脚 ----
                        // 去掉旧版那个 ❤：它不是图标也不是排版元素，字体缺字时
                        // 会变成方框（WinUI 的图标应该走 `SymbolIcon`/`FontIcon`，
                        // 而这两者当前都不支持自定义字号/颜色，见能力审计）。
                        kit::caption(format!("Bili-rs v{version} · 用 Rust 构建"))
                            .foreground(kit::text_secondary())
                            .horizontal_alignment(HorizontalAlignment::Center),
                    )),
            ),
    ).into()
}

/// 等宽卡片墙：卡片按每行 `PER_ROW` 张铺开（WinUI 没有 `WrapPanel`，这是它在
/// `Grid` 上的最小实现）。
///
/// 每行用 `Star` **等分**，不用横向 `StackPanel`：StackPanel 按内容宽度排子元素且
/// 不参与拉伸，于是同一行里卡片宽度各不相同、整墙右侧留出一大片空白（旧实现就是
/// 这样，二维码卡片还因为固定宽度而与技术栈卡片宽度不一致）。
///
/// 局限（reactor 能力边界，写在这里以免下次再踩）：`WrapPanel` 与 `ItemsWrapGrid`
/// 都不存在；唯一能折行的 `VariableSizedWrapGrid` 要求**全网格统一**的单元格宽高
/// （`item_width` / `item_height` 是单个 f64），宽度不一的卡片放进去会互相挤压。
/// 因此本函数按固定列数分行，不随窗口宽度改变列数（那需要元素级尺寸观测）。
fn wrap_panel(cards: Vec<View>) -> View {
    const PER_ROW: usize = 3;
    let columns: Vec<GridLength> = (0..PER_ROW).map(|_| GridLength::Star(1.0)).collect();
    let mut grid_rows: Vec<View> = Vec::new();
    for chunk in cards.chunks(PER_ROW) {
        let mut cells: Vec<View> = Vec::with_capacity(PER_ROW);
        for (j, card) in chunk.iter().cloned().enumerate() {
            // 网格位置只能挂在控件 builder 上，`View` 挂不了附加属性 → 每格包一层
            // `Border` 承载 `grid_column`（与 `row()` 里同一手法）。末行不足
            // `PER_ROW` 张时列数不变、缺的格子留空，卡片宽度因此与其它行一致。
            cells.push(
                Border::new()
                    .grid_column(j as i32)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .content(card)
                    .into(),
            );
        }
        grid_rows.push(
            Grid::new()
                .columns(columns.clone())
                .column_spacing(12.0)
                .keyed_children(
                    cells
                        .into_iter()
                        .enumerate()
                        .map(|(j, v)| KeyedView::new(j as u64, v)),
                )
                .into(),
        );
    }
    StackPanel::new()
        .spacing(12.0)
        .keyed_children(
            grid_rows
                .into_iter()
                .enumerate()
                .map(|(i, v)| KeyedView::new(i as u64, v)),
        )
        .into()
}

// ===================== 测试 =====================

#[cfg(test)]
mod tests {
    use crate::prefs::danmaku::{block_words_from_text, block_words_to_text};

    /// 规则框的多行文本 → `Vec<String>`：**一行一条**，空行丢弃、每行 `trim`、
    /// 保持书写顺序。
    ///
    /// 这几条正是"用户看得见"的语义：多敲两个回车不该在磁盘上留下一条空规则
    /// （内核会把它报成 `RuleError::Empty`，"规则错误 1 条未生效"），粘贴进来的
    /// 缩进也不该变成规则的一部分（`  广告  ` 与 `广告` 必须是同一条）。
    #[test]
    fn rules_text_splits_by_line_trims_and_keeps_order() {
        let text = "\n  广告  \n\nre:^\\d+$\n   \r\ntype:repeat\nlast\n";
        assert_eq!(
            block_words_from_text(text),
            vec!["广告", "re:^\\d+$", "type:repeat", "last"],
        );
    }

    /// 空/全空白文本 → 空表（"一条规则都不屏蔽"是合法配置，不是输入错误）。
    #[test]
    fn blank_rules_text_yields_no_rules() {
        assert!(block_words_from_text("").is_empty());
        assert!(block_words_from_text("\n\n   \n\t\n").is_empty());
    }

    /// 行内的空格**保留**（`ci: 文本` 里空格是规则的一部分），重复项只留第一次
    /// 出现的位置——与 `DanmakuStyle::clamp_to_ui_range` 的口径一致。
    #[test]
    fn rules_text_keeps_inner_spaces_and_dedups() {
        assert_eq!(
            block_words_from_text("ci: a b\n广告\n广告\n[刷屏]"),
            vec!["ci: a b", "广告", "[刷屏]"],
        );
    }

    /// 多行文本与规则列表互为往返：设置页渲染期回填的文本、用户按原样点「应用」
    /// 写回去的，必须是同一份配置（否则每点一次「应用」都会悄悄改一次配置）。
    #[test]
    fn rules_text_round_trips_through_text() {
        let words = vec!["广告".to_string(), "re:^\\d+$".to_string()];
        let text = block_words_to_text(&words);
        assert_eq!(text, "广告\nre:^\\d+$");
        assert_eq!(block_words_from_text(&text), words);
    }
}
