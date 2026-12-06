//! 卡片公共件：事件回调契约（[`CardHandlers`]）+ 通用视频卡片渲染 + 观看时间格式化。
//!
//! **为什么这些东西扎堆在这里（层边界）**：
//!
//! * [`CardHandlers`] 原先定义在 `ui/page/home.rs` 里，但它的真实身份是**全站契约**
//!   ——`app.rs`（首页 handlers 缓存）、`ui/page/me.rs`（我的页卡片）、
//!   `window/up.rs`（UP 空间投稿 / 合集 handlers 缓存）三处的缓存表 value 都是它。
//!   "首页的私有类型"被当成公共契约用的直接后果，是 window 层为了拿一个类型别名
//!   不得不依赖某个**页面**模块（`window::up → ui::page::home`）。放到这里之后，
//!   各层依赖的是一个 UI 公共件，而不是某个页面。构造入口也收拢到 [`handlers`]：
//!   元组的字段顺序（点击 / 进入 / 退出）此前在四处各写一遍，错位一次就是"点击
//!   触发了 hover"这类极难查的事件错配。
//! * [`video_card`] 与看时间格式化（[`ViewClock`] / [`fmt_view_time`]）同理：它们
//!   既被"我的页"（`ui/page/me.rs`）用，也被私密 Tab（[`crate::ui::private_tabs`]，
//!   由 UP 空间窗口调用）用。谁都不该依赖另一个页面模块，所以公共件下沉到本模块：
//!   `ui/private_tabs` 与 `ui/page/me` 现在都只向上依赖 `ui::card`。

use windows_reactor::*;

use crate::model::fmt_duration;
use crate::ui::kit;
use crate::core::image_cache::display_uri;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

/// hover 时卡片的上浮量（DIP）。负值 = 向上。
///
/// `pub` 是因为搜索页的结果卡片（`ui/page/search.rs::search_video_card`）与这里的
/// 卡片是同一套 hover 语言：上浮量必须同源，两处各写一个 4.0 早晚会漂。
pub const CARD_HOVER_LIFT_DIP: f64 = 4.0;

/// hover 时卡片的放大倍率（1.0 = 不缩放），与上浮叠加成"向观察者浮起"的观感。
///
/// 缩放与位移都是**组合层属性**：不参与布局、不会把相邻卡片挤走，也不会像
/// 改 `margin`/`padding` 那样触发重排。
///
/// 这里之所以能安全缩放：reactor 侧"缩放原点只在 `scale` 下发那一刻按
/// `ActualWidth/Height` 反算一次"的缺陷已修——旧行为在挂载首帧（元素尚未测量、
/// 尺寸读到 0）会把原点定在左上角，以"已激活"状态挂载的卡片整体偏向右下。
/// 现在原点由 native 侧在**真实测量尺寸**上维持（`native/winui/mod.rs` 的
/// `WinUiRuntime::sync_scale_center`：下发时能读到尺寸就立即设，随后由
/// `SizeChanged` 跟随尺寸变化）。
pub const CARD_HOVER_SCALE: f64 = 1.02;

/// 卡片 hover「激活动画」的**唯一**实现点。
///
/// 全站卡片（首页瀑布流 / 直播 / 我的 / 历史收藏 / UP 空间投稿与合集）都只经
/// 这一个方法挂位移与缩放。为什么必须收敛到一处：
///
/// * `translation` / `scale` 必须**每拍都声明**（未 hover 时给 0.0 / 1.0 的显式
///   终值）——只在 hover 时声明会让"离开"那一刻瞬间跳回，比没有动画更生硬；
///   各调用点各写一遍则迟早漏掉某一拍。
/// * 时长一律走 `kit::motion(MotionRole::Hover)`（标准档 150ms，
///   `docs/ui-blueprint.md` 的 hover 时长）；档位设成「关闭」时它返回 `None`，
///   元素上的过渡被清掉、直接给出终值（不是"0ms 动画"）。
///
/// 唯一的例外是搜索页（`ui/page/search.rs`）：它同样是同源常量 +
/// `kit::motion` 的手写版本（上浮量取自 [`CARD_HOVER_LIFT_DIP`]），但尚未走本
/// 方法，因而**没有缩放**——接入只需要把那里两处 `.translation(..)` /
/// `.translation_transition(..)` 换成 `.hover_lift(hovered)`。
pub trait CardHover {
    /// hover 时上浮 + 轻微放大；未 hover 时显式回到原位与原始大小。
    fn hover_lift(self, hovered: bool) -> Self;
}

impl CardHover for Border {
    fn hover_lift(self, hovered: bool) -> Self {
        // ⚠️ 迁移：新版 `*_transition` 收裸 `Duration`（不再收 `Option`），而
        // `kit::motion` 在"关闭动画"档返回 `None` —— 用零时长等价表达"无过渡"。
        let motion = kit::motion(kit::MotionRole::Hover).unwrap_or(std::time::Duration::ZERO);
        // ⚠️ 迁移（2026-10-24 合并后）：`Border::translation` **又回到两个 f64 参数**
        //（`(x, y)`，DIP），不再收 `Vector3` —— 旧的 `translation_y()` 辅助随之作废。
        let (dx, dy) = hover_lift_offset(hovered);
        self.translation(dx, dy)
            .translation_transition(motion)
            .scale(hover_scale(hovered), hover_scale(hovered))
            .scale_transition(motion)
    }
}

/// hover 位移终值（DIP）：上浮 [`CARD_HOVER_LIFT_DIP`]；未 hover 显式回 0
/// （**不是**清除）。
///
/// 返回 `(x, y)` 而不是 `Vector3`：`translation` 现在就是两参形态，多造一个
/// `Vector3` 再拆回两个 `f64` 纯属绕路。当年引入 `translation_y` 是为了省掉
/// `Vector3` 分量是 `f32` 带来的 `as f32`——那个理由现在不存在了。
fn hover_lift_offset(hovered: bool) -> (f64, f64) {
    (0.0, if hovered { -CARD_HOVER_LIFT_DIP } else { 0.0 })
}

/// hover 缩放终值：放大 [`CARD_HOVER_SCALE`]；未 hover 显式回 1.0（**不是**清除）。
fn hover_scale(hovered: bool) -> f64 {
    if hovered { CARD_HOVER_SCALE } else { 1.0 }
}

/// 单张卡片的三类事件回调：点击打开、指针进入（hover 变粉）、指针退出。
/// 由 app.rs 按 bvid 缓存为稳定 `Callback`：卡片渲染重用时三个闭包跨渲染仍是
/// 同一个 `Rc`（`Callback` 内部是 `Rc<dyn Fn(T) -> bool>`，`PartialEq` =
/// `Rc::ptr_eq` 或两侧 identity 相等；`Callback::new` 的 identity 是 `None`）→
/// planner 判定 `callback_changed` 为假，省掉每张卡的闭包构造 + 一次
/// `SetRoutedCallback`（native 侧 `routed_callbacks` 表项插入/替换）。
/// ⚠️ 省掉的**只有这两项**，不是"跳过 diff"：reactor 里**没有** `can_skip_update`
/// / "未变化子树跳过 reconcile" 这类机制（全源码检索零命中），组件收到消息一律
/// 重跑 `view()` 并全量 reconcile；`SubscribeEvent` 也只在订阅 active 状态翻转时
/// 下发，与回调身份无关。真降本只有两条路：① 少发消息（事件驱动 / 定时器降频）；
/// ② 少放元素（虚拟化 / 长列表拆子组件）。
pub type CardHandlers = (Callback<()>, Callback<PointerEventInfo>, Callback<()>);

/// 构造一组卡片回调（**顺序的唯一真源**：点击、指针进入、指针退出）。
///
/// 三个闭包按 `Fn` 传入：`Callback::new` 只要求 `Fn(T)`，捕获值要在闭包内
/// `clone` 而不是按值移入（按值移入会让闭包退化成 `FnOnce`，编译不过）。
pub fn handlers(
    tapped: impl Fn() + 'static,
    entered: impl Fn() + 'static,
    exited: impl Fn() + 'static,
) -> CardHandlers {
    (
        Callback::<()>::new(move |()| tapped()),
        Callback::<PointerEventInfo>::new(move |_| entered()),
        Callback::<()>::new(move |()| exited()),
    )
}

/// 文本区固定高度（等高化）：标题(2行) + UP主 + 元信息行 + 间距。固定高度
/// 让所有卡片等高（grid 行高稳定、文字不重叠）——首页卡片的等高化方案。
const CARD_TEXT_AREA_H: f64 = 104.0;

/// 通用视频卡片（首页/历史/收藏/稍后再看统一）：纵向，封面上 / 文本下。
/// 封面 16:10 随列宽，底部可选观看进度条；文本区固定高度（等高化根治文字
/// 重叠）。`meta` 是文本区最后一行（粉色，如"🕐 今天 14:32" / "x播放 · 看到 y"），
/// `progress_ratio` 为封面底部进度条比例（0..=1，None = 不显示进度条）。
#[allow(clippy::too_many_arguments)]
pub fn video_card(
    bvid: &str,
    title: &str,
    cover: &str,
    up_name: &str,
    duration_secs: u64,
    meta: &str,
    progress_ratio: Option<f64>,
    cover_h: f64,
    hovered: bool,
    // 卡片事件回调（tapped / entered / exited）。由调用方按 bvid 缓存为稳定
    // `Callback`（`Callback` 的 PartialEq 是 `Rc::ptr_eq` 或 identity 相等）→
    // 重渲染时这三个回调身份不变，省掉每张卡的闭包构造 + 一次
    // `SetRoutedCallback`（事件回调表项替换）。此前每张卡每次渲染都新建三个闭包
    // （几百张卡 = 几百次闭包分配 + 每次渲染几百次表替换），是历史/稍后再看页
    // 滚动与 hover 掉帧的主因之一。
    // ⚠️ 省的是这两项，**不是**"跳过 diff"：reactor 没有 `can_skip_update` /
    // "未变化子树跳过 reconcile" 的机制，卡片不会因为回调没变就免掉 reconcile
    // （首页 feed_card 同款做法）。
    handlers: CardHandlers,
) -> View {
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };
    let duration = fmt_duration(duration_secs);
    let cover_uri = display_uri(cover);
    // 稳定 key（bvid）改由调用方交给 `keyed_children`（新版没有 `.with_key`），
    // 因此函数体内不再直接使用 bvid。
    let _ = bvid;

    // 封面（grid 叠放：灰底占位 + 图片 + 时长角标 + 底部观看进度条）
    let cover = Grid::new()
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            // 灰底占位：图片解码完成前显示（避免封面空白闪烁）
            Border::new()
                .background(Color {
                    a: 255,
                    r: 0x1F,
                    g: 0x1F,
                    b: 0x24,
                })
                .height(cover_h)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(StackPanel::new()),
            // `Image::source` 返回 `Result`（URI 校验可能失败）：失败时回退为空
            // Image，只留灰底占位，不让整张卡片渲染失败。`decode_width` 限制解码
            // 宽度，避免按原始分辨率解码整张封面。
            Image::new()
                .source(cover_uri)
                .unwrap_or_else(|_| Image::new())
                .decode_width(320)
                .stretch(Stretch::UniformToFill)
                .height(cover_h)
                .horizontal_alignment(HorizontalAlignment::Stretch),
            // 时长角标（右下角，黑色半透明）
            Border::new()
                .background(Color {
                    a: 150,
                    r: 0,
                    g: 0,
                    b: 0,
                })
                .corner_radius(4.0)
                .padding(4.0)
                .margin(6.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .vertical_alignment(VerticalAlignment::Bottom)
                .content(kit::text_block(&duration).font_size(11.0).foreground(white)),
        ));
    // cover 是外层 Grid（具体类型）：match 两分支都保持 Grid——Some 分支
    // 包 border 让外层 cover 获得 grid 位置修饰（新 reactor 只在具体控件
    // 类型上开放 grid_row/grid_column）。
    let cover = match progress_ratio {
        Some(ratio) => Grid::new()
            .columns([GridLength::STAR])
            .rows([GridLength::STAR])
            .children((
                Border::new().grid_column(0).grid_row(0).content(cover),
                // 观看进度条（封面底部，粉色填充比例）
                Border::new()
                    .grid_column(0)
                    .grid_row(0)
                    .vertical_alignment(VerticalAlignment::Bottom)
                    .content(
                        ProgressBar::new()
                            .minimum(0.0)
                            .maximum(100.0)
                            .value(ratio * 100.0)
                            .foreground(kit::accent())
                            .height(4.0)
                            .horizontal_alignment(HorizontalAlignment::Stretch)
                            .vertical_alignment(VerticalAlignment::Bottom),
                    ),
            )),
        None => cover,
    };
    let cover = Border::new().corner_radius(8.0).content(cover);

    let (tapped, entered, exited) = handlers;
    Border::new()
        .corner_radius(10.0)
        .background(kit::card_bg())
        .border_brush(if hovered { kit::accent() } else { kit::card_border() })
        .border_thickness(Thickness::uniform(1.0))
        // hover「激活动画」：上浮 + 轻微放大，位移/缩放与补间时长全部走
        // [`CardHover::hover_lift`]（唯一真源），这里不再各写一份字面量。
        .hover_lift(hovered)
        // 卡片点击 → 打开详情。用 `on_tapped`（Tapped 路由事件：按下与抬起都在
        // 同一元素内才算点击），在卡片上拖动后抬起不触发。`tapped` / `entered` /
        // `exited` 是按 bvid 缓存的同一个 `Callback`（Clone 只加一次 `Rc` 引用），
        // 直接透传即保住回调身份 → 省掉一次 `SetRoutedCallback` 表替换（**不是**
        // "跳过 diff"，reactor 无此机制）；只有 `exited` 需要适配载荷（app.rs 约定
        // 收 `Callback<()>`，而 `on_pointer_exited` 的载荷是 `PointerEventInfo`）
        // ——这层包装每次渲染都是新 `Rc`，这一项的 `SetRoutedCallback` 省不掉。
        .on_tapped(tapped)
        .on_pointer_entered(entered)
        .on_pointer_exited(move |_info: PointerEventInfo| {
            exited.call(());
        })
        .content(
            // 卡片内边距由 StackPanel 自己承担（`StackPanel::padding`）
            StackPanel::new().spacing(10.0).margin(12.0).children((
                cover,
                // 文本区：固定高度（等高化，根治文字重叠）。标题(2行截断) + UP主 + 元信息
                StackPanel::new()
                    .spacing(4.0)
                    .height(CARD_TEXT_AREA_H)
                    .vertical_alignment(VerticalAlignment::Top)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .children((
                        kit::text_block(title)
                            .font_size(15.0)
                            .font_weight(FontWeight::BOLD)
                            .text_wrapping(TextWrapping::Wrap)
                            .max_lines(2)
                            .text_trimming(TextTrimming::CharacterEllipsis)
                            .foreground(if hovered { kit::accent() } else { kit::text_primary() }),
                        kit::text_block(up_name)
                            .font_size(13.0)
                            .foreground(kit::text_secondary())
                            .text_wrapping(TextWrapping::Wrap)
                            .max_lines(1)
                            .text_trimming(TextTrimming::CharacterEllipsis),
                        kit::text_block(meta)
                            .font_size(12.0)
                            .foreground(kit::accent())
                            .text_wrapping(TextWrapping::Wrap)
                            .max_lines(1)
                            .text_trimming(TextTrimming::CharacterEllipsis),
                    )),
            )),
        ).into()
}

/// 观看时间格式化所需的"时间上下文"：本地时区对象 + "现在"的本地时间。
///
/// `view()` 每次状态变化都完整重跑（hover 划过每张卡都会触发一次），历史又能
/// 分页到 200 条 —— 原先每张卡各自 `TimeZone::system()` + 两次 `to_zoned`（外加
/// 一次 `SystemTime::now()`），一帧就是数百次时区转换压在 UI 线程上。把时区与
/// "现在"提到循环外只算一次，逐卡复用（每卡只剩 1 次 `to_zoned`）。
pub struct ViewClock {
    /// 系统本地时区（jiff 的 `TimeZone` 内部是 Arc，clone 只加引用计数）
    tz: TimeZone,
    /// 当前时间（秒）所在的 UTC 天序号（沿用原实现的"今天/昨天"判定口径）
    today: u64,
    /// "现在"所在年份（本地时区；跨年时用来决定要不要显示年份）
    now_year: Option<i32>,
}

impl ViewClock {
    pub fn new() -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let tz = TimeZone::system();
        Self {
            now_year: local_parts(now, &tz).map(|(y, _, _, _, _)| y),
            today: now / 86_400,
            tz,
        }
    }
}

/// 秒级时间戳 → 本地时区的 (年, 月, 日, 时, 分)
/// （jiff 的 year 为 i16、month/day/hour/minute 为 i8，统一转成 i32/u32 便于格式化）
fn local_parts(secs: u64, tz: &TimeZone) -> Option<(i32, u32, u32, u32, u32)> {
    let ts = Timestamp::from_second(secs as i64).ok()?;
    let z = ts.to_zoned(tz.clone());
    Some((
        z.date().year() as i32,
        z.date().month() as u32,
        z.date().day() as u32,
        z.time().hour() as u32,
        z.time().minute() as u32,
    ))
}

/// 观看时间：今天/昨天显示"HH:MM"，更早显示"MM-DD HH:MM"（跨年带年份）。
/// 本地时区由 jiff 处理（与播放页 fmt_pubdate 一致，不写死 UTC 偏移）。
/// `clock` 由调用方在循环外构造一次（见 [`ViewClock`]），避免逐卡重算时区。
pub fn fmt_view_time(secs: u64, clock: &ViewClock) -> String {
    let day = secs / 86_400;
    match (local_parts(secs, &clock.tz), clock.now_year) {
        (Some((y, m, d, h, mi)), Some(cy)) => {
            let hhmm = format!("{h:02}:{mi:02}");
            if day == clock.today {
                format!("今天 {hhmm}")
            } else if day + 1 == clock.today {
                format!("昨天 {hhmm}")
            } else if y == cy {
                format!("{m:02}-{d:02} {hhmm}")
            } else {
                format!("{y}-{m:02}-{d:02}")
            }
        }
        _ => String::new(),
    }
}

#[cfg(test)]
mod hover_tests {
    use super::*;

    /// hover「激活动画」的参数**同源**：上浮量只能出自 [`CARD_HOVER_LIFT_DIP`]，
    /// 且未 hover 时给的是**显式终值 0.0**（不是 `None` / 清除）——只在 hover 时
    /// 声明位移会让"离开"那一刻瞬间跳回，比没有动画更生硬（见 [`CardHover`]）。
    #[test]
    fn hover_lift_offset_is_the_shared_source() {
        // `translation` 是 `(x, y)` 两参形态，辅助函数直接返回这一对：
        // 水平恒 0、垂直 hover 时上浮、未 hover 显式回 0。
        let (dx, dy) = hover_lift_offset(true);
        assert_eq!(dx, 0.0);
        assert_eq!(dy, -CARD_HOVER_LIFT_DIP);

        let (rx, ry) = hover_lift_offset(false);
        assert_eq!(rx, 0.0);
        assert_eq!(ry, 0.0);
    }

    /// 缩放与位移受同一套约束：hover 放大 [`CARD_HOVER_SCALE`]、未 hover 显式
    /// 1.0；倍率必须"轻微"（1 < s ≤ 1.05），再大就会盖住相邻卡片的观感。
    #[test]
    fn hover_scale_is_the_shared_source() {
        assert_eq!(hover_scale(true), CARD_HOVER_SCALE);
        assert_eq!(hover_scale(false), 1.0);
        assert!(CARD_HOVER_SCALE > 1.0 && CARD_HOVER_SCALE <= 1.05);
    }

    /// 方向锚点：上浮量是**正**常量、且位移是**向上**（负 Y）。
    /// 写成 `+CARD_HOVER_LIFT_DIP` 会让卡片往下掉——这类方向错误在纯函数层面就能挡住。
    #[test]
    fn hover_lift_is_upward() {
        assert!(CARD_HOVER_LIFT_DIP > 0.0);
        // `translation` 是 `(x, y)`，向上是负 Y —— 取第 2 个分量。
        assert!(hover_lift_offset(true).1 < 0.0);
    }
}
