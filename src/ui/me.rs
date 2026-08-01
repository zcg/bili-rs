//! 我的页（MVP：登录引导 + 功能占位卡片，见 ui-blueprint.md §4.7）

use windows_reactor::*;

const BILI_PINK: Color = Color {
    a: 255,
    r: 0xFB,
    g: 0x72,
    b: 0x99,
};
const TEXT_PRIMARY: Color = Color {
    a: 255,
    r: 0x18,
    g: 0x19,
    b: 0x1C,
};
const TEXT_SECONDARY: Color = Color {
    a: 255,
    r: 0x61,
    g: 0x66,
    b: 0x6D,
};
const CARD_BG: Color = Color {
    a: 255,
    r: 0xF6,
    g: 0xF7,
    b: 0xFB,
};

pub fn me_ui(cx: &mut RenderCx, on_open_settings: impl Fn() + Clone + 'static) -> Element {
    let _ = cx;
    // MVP 未登录态：引导卡片（扫码登录 M3 实现）
    vstack((
        // 头像占位（圆形）
        border(Element::Empty)
            .width(64.0)
            .height(64.0)
            .background(TEXT_SECONDARY)
            .corner_radius(32.0),
        text_block("登录后同步你的收藏与历史")
            .font_size(16.0)
            .foreground(TEXT_PRIMARY),
        button("扫码登录")
            .background(BILI_PINK)
            .foreground(Color {
                a: 255,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            })
            .padding(16.0),
        caption("Cookie 导入（即将上线）")
            .foreground(TEXT_SECONDARY)
            .font_size(12.0),
        // 功能卡片（设置已激活）
        hstack((
            placeholder_card("⏱ 历史记录"),
            placeholder_card("⭐ 收藏"),
            placeholder_card("📋 稍后再看"),
        ))
        .spacing(16.0),
        // 设置
        border(
            vstack((text_block("⚙ 设置").font_size(14.0).bold(), caption("CDN 加速 / 播放选项").foreground(TEXT_SECONDARY)))
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Center),
        )
        .corner_radius(8.0)
        .background(CARD_BG)
        .padding(24.0)
        .on_tapped(on_open_settings),
    ))
    .spacing(16.0)
    .horizontal_alignment(HorizontalAlignment::Center)
    .vertical_alignment(VerticalAlignment::Center)
    .padding(24.0)
    .into()
}

fn placeholder_card(title: &str) -> Element {
    border(
        vstack((
            text_block(title).font_size(14.0).bold(),
            caption("即将上线").foreground(TEXT_SECONDARY),
        ))
        .spacing(8.0)
        .horizontal_alignment(HorizontalAlignment::Center),
    )
    .corner_radius(8.0)
    .background(CARD_BG)
    .padding(24.0)
    .into()
}
