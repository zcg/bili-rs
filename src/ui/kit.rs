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
