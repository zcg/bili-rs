//! 视觉基础件：旧 windows-reactor 的 type-ramp 便捷函数在新版被移除（新版要求
//! 显式 builder），这里按旧实现的**精确数值**重建，保证迁移后排版不漂移。
//!
//! 数值来源（windows-rs 提交 `65066a710`）：
//! `crates/libs/reactor/src/core/widgets/text_block.rs` 末尾的
//! "Type-ramp factories (WinUI 3 spec)" 一节。

use windows_reactor::*;

/// 14px Normal —— 与旧 `text_block(s)` 完全一致（WinUI TextBlock 默认字号即 14）。
pub fn text_block(text: impl Into<String>) -> TextBlock {
    TextBlock::new().text(text)
}

/// 28px Semibold —— 页面/分区标题（旧 `title(s)`）。
pub fn title(text: impl Into<String>) -> TextBlock {
    TextBlock::new()
        .text(text)
        .font_size(28.0)
        .font_weight(FontWeight::SEMI_BOLD)
}

/// 20px Semibold —— 次级标题（旧 `subtitle(s)`）。
pub fn subtitle(text: impl Into<String>) -> TextBlock {
    TextBlock::new()
        .text(text)
        .font_size(20.0)
        .font_weight(FontWeight::SEMI_BOLD)
}

/// 18px Normal —— 大号正文（旧 `body_large(s)`）。
pub fn body_large(text: impl Into<String>) -> TextBlock {
    TextBlock::new().text(text).font_size(18.0)
}

/// 14px Semibold —— 强调正文（旧 `body_strong(s)`）。
pub fn body_strong(text: impl Into<String>) -> TextBlock {
    TextBlock::new()
        .text(text)
        .font_size(14.0)
        .font_weight(FontWeight::SEMI_BOLD)
}

/// 14px Normal —— 标准正文（旧 `body(s)`）。
pub fn body(text: impl Into<String>) -> TextBlock {
    TextBlock::new().text(text).font_size(14.0)
}

/// 12px Normal —— 说明文字与次要标签（旧 `caption(s)`）。
///
/// 全站播放量/弹幕数/时长角标等小字都走这里，迁移时务必认准 12px
/// ——旧实现就是这个值，改成 13/14 会让整站小字变粗。
pub fn caption(text: impl Into<String>) -> TextBlock {
    TextBlock::new().text(text).font_size(12.0)
}

/// 轻度错误条底色：深色半透明（比页面上那个"正在刷新"浮窗更淡——它是贴着列表
/// 上沿的一条信息条，不是浮窗），与全站卡片/浮层的深色材质语言一致。
const INLINE_ERROR_BG: Color = Color {
    a: 190,
    r: 0x2A,
    g: 0x1E,
    b: 0x24,
};
/// 轻度错误条描边：低透明度品牌粉（提示"这条是失败态"但不出圈，整块仍是深色）
const INLINE_ERROR_BORDER: Color = Color {
    a: 96,
    r: 0xFB,
    g: 0x72,
    b: 0x99,
};
/// 轻度错误条文字：与卡片主文字同色（浅色浮在深色底上）
const INLINE_ERROR_TEXT: Color = Color {
    a: 255,
    r: 0xEF,
    g: 0xEF,
    b: 0xF3,
};

/// 「列表**已有内容**时失败」的轻量错误条：一行文案 + 「重试」按钮，插在列表上方。
///
/// 专给"内容已经渲染出来了、只是这次翻页/加载更多失败"的场景用（首页、直播页
/// 的触底分页失败）。这类失败原先完全不可见——错误只在"列表为空"分支渲染，于是
/// 列表停在原地、既不报错也不来新内容，用户只会觉得客户端卡住了。
///
/// 形态分工（**不要互相替代**）：列表为空的首屏失败仍然走各页原有的**完整错误
/// 块**（18px 标题 + 完整错误文案 + 按钮）——首屏什么都没显示出来，提示得重；
/// 这里只在已有内容上面补一条紧凑信息，所以刻意做得轻（13px 小字、最长两行、
/// 超长省略；完整文案在首屏错误块里是全量展示的）。
///
/// 视觉与首页/直播卡片同一套颜色（见上方常量），首页与直播页共用这一份实现，
/// 避免两处各画一遍导致形态漂移。
pub fn inline_error(text: impl Into<String>, on_retry: impl Fn() + Clone + 'static) -> View {
    Border::new()
        .background(INLINE_ERROR_BG)
        .border_brush(INLINE_ERROR_BORDER)
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(8.0)
        .padding(Thickness::new(12.0, 8.0, 12.0, 8.0))
        // 左右 16 与两页内容区对齐（ScrollViewer 的 16 内边距 / 直播 tab 栏的
        // 16 左内边距）；上 8 是它与上方内容之间的间隙。
        .margin(Thickness::new(16.0, 8.0, 16.0, 0.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            // 用 Grid 两列（文案 STAR + 按钮 Auto）而不是横向 StackPanel：横向
            // StackPanel 给子元素的是无限宽，长文案不会换行、会被拉成一整行把
            // 按钮顶出可视区；STAR 列才有确定宽度可换行。
            // 两个子元素各包一层 Border 承载网格位置：`View`（builder 已被
            // `content()` 消费）挂不了 grid_column，Border 可以。
            Grid::new()
                .columns([GridLength::Star(1.0), GridLength::Auto])
                .column_spacing(12.0)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    Border::new()
                        .grid_column(0)
                        .vertical_alignment(VerticalAlignment::Center)
                        .content(
                            text_block(text)
                                .font_size(13.0)
                                .foreground(INLINE_ERROR_TEXT)
                                .text_wrapping(TextWrapping::Wrap)
                                .max_lines(2)
                                .text_trimming(TextTrimming::CharacterEllipsis),
                        ),
                    Border::new()
                        .grid_column(1)
                        .vertical_alignment(VerticalAlignment::Center)
                        .content(Button::new().on_click(on_retry).content("重试")),
                )),
        )
}
