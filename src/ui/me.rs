//! 我的页：登录态 + 功能入口卡片（深色亚克力风格，见 ui-blueprint.md §4.7）
//!
//! 未登录：扫码登录引导；已登录：头像/昵称 + 退出登录。
//! 用户信息由 app.rs 的 use_resource 后台拉取（nav 接口），本组件纯渲染。

use windows_reactor::*;

use crate::service::auth::LoginUser;

const BILI_PINK: Color = Color {
    a: 255,
    r: 0xFB,
    g: 0x72,
    b: 0x99,
};
/// 深色亚克力背景上的浅色文字
const TEXT_PRIMARY: Color = Color {
    a: 255,
    r: 0xEF,
    g: 0xEF,
    b: 0xF3,
};
const TEXT_SECONDARY: Color = Color {
    a: 255,
    r: 0xA2,
    g: 0xA7,
    b: 0xB0,
};
/// 卡片背景：全透明（亚克力透出），靠描边界定
const CARD_BG: Color = Color {
    a: 0,
    r: 0xF6,
    g: 0xF7,
    b: 0xFB,
};
/// 描边（半透明白）
const CARD_BORDER: Color = Color {
    a: 0x80,
    r: 0xFF,
    g: 0xFF,
    b: 0xFF,
};

#[allow(clippy::too_many_arguments)]
pub fn me_ui(
    logged_in: bool,
    acct: Resource<Option<LoginUser>>,
    on_login: impl Fn() + Clone + 'static,
    on_logout: impl Fn() + Clone + 'static,
    on_open_settings: impl Fn() + Clone + 'static,
) -> Element {
    // 登录用户信息（未登录/加载中/失败 → None）
    let user = match &acct {
        Resource::Ready(v) => v.clone(),
        _ => None,
    };

    // 头像区
    let avatar: Element = match &user {
        Some(u) if !u.face.is_empty() => border(
            Image::new_with_uri(&u.face)
                .stretch(Stretch::UniformToFill)
                .width(64.0)
                .height(64.0),
        )
        .corner_radius(32.0)
        .into(),
        _ => border(Element::Empty)
            .width(64.0)
            .height(64.0)
            .background(Color {
                a: 120,
                r: 0xA2,
                g: 0xA7,
                b: 0xB0,
            })
            .corner_radius(32.0)
            .into(),
    };

    // 身份区（登录态切换）
    let identity: Element = if logged_in {
        vstack((
            text_block(user.as_ref().map(|u| u.uname.as_str()).unwrap_or("已登录"))
                .font_size(16.0)
                .bold()
                .foreground(TEXT_PRIMARY),
            text_block("已通过扫码登录")
                .font_size(12.0)
                .foreground(BILI_PINK),
            button("退出登录")
                .foreground(TEXT_SECONDARY)
                .on_click({
                    let on_logout = on_logout.clone();
                    move || on_logout()
                }),
        ))
        .spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .into()
    } else {
        vstack((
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
                .padding(16.0)
                .on_click({
                    let on_login = on_login.clone();
                    move || on_login()
                }),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .into()
    };

    // 功能卡片（登录后为"即将上线"，MVP 占位）
    let feature_cards = hstack((
        placeholder_card("⏱ 历史记录"),
        placeholder_card("⭐ 收藏"),
        placeholder_card("📋 稍后再看"),
    ))
    .spacing(16.0);

    vstack((
        avatar,
        identity,
        feature_cards,
        // 设置
        border(
            vstack((
                text_block("⚙ 设置").font_size(14.0).bold().foreground(TEXT_PRIMARY),
                caption("CDN 加速 / 播放选项").foreground(TEXT_SECONDARY),
            ))
            .spacing(8.0)
            .horizontal_alignment(HorizontalAlignment::Center),
        )
        .corner_radius(10.0)
        .background(CARD_BG)
        .border_brush(CARD_BORDER)
        .border_thickness(Thickness::uniform(1.0))
        .padding(24.0)
        .on_tapped({
            let on_open_settings = on_open_settings.clone();
            move || on_open_settings()
        }),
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
            text_block(title).font_size(14.0).bold().foreground(TEXT_PRIMARY),
            caption("即将上线").foreground(TEXT_SECONDARY),
        ))
        .spacing(8.0)
        .horizontal_alignment(HorizontalAlignment::Center),
    )
    .corner_radius(10.0)
    .background(CARD_BG)
    .border_brush(CARD_BORDER)
    .border_thickness(Thickness::uniform(1.0))
    .padding(24.0)
    .into()
}
