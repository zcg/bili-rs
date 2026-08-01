//! 设置页：CDN 选择与测速（参考 PiliPlus）
//! 纯渲染：状态在 app.rs（hooks 固定序列）。

use windows_reactor::*;

use crate::cdn::{self, CDN};

/// 背景材质选项
#[derive(Clone, Copy, PartialEq)]
pub enum BackdropOption {
    Mica,
    MicaAlt,
    Acrylic,
    None,
}

impl BackdropOption {
    pub fn desc(&self) -> &'static str {
        match self {
            Self::Mica => "Mica 云母",
            Self::MicaAlt => "Mica Alt 云母（替代）",
            Self::Acrylic => "Acrylic 亚克力",
            Self::None => "无（不透明）",
        }
    }
}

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
const SELECTED_BG: Color = Color {
    a: 40,
    r: 0xFB,
    g: 0x72,
    b: 0x99,
};

pub fn settings_ui(
    cx: &mut RenderCx,
    speeds: &[(String, f64)],
    testing: bool,
    on_select: impl Fn(String) + Clone + 'static,
    on_test: impl Fn() + Clone + 'static,
    on_back: impl Fn() + Clone + 'static,
    backdrop: BackdropOption,
    on_backdrop: impl Fn(BackdropOption) + Clone + 'static,
    on_decode: impl Fn(String) + Clone + 'static,
) -> Element {
    let _ = cx;
    let current = cdn::current_name();

    let mut rows: Vec<Element> = Vec::with_capacity(cdn::CDN_LIST.len());
    for cdn in cdn::CDN_LIST {
        let selected = cdn.name == current;
        let speed = speeds
            .iter()
            .find(|(name, _)| name == cdn.name)
            .map(|(_, s)| format!("{s:.1} MB/s"))
            .unwrap_or_else(|| "-".to_string());
        let name = cdn.name.to_string();
        let on_select = on_select.clone();
        rows.push(
            border(
                hstack((
                    // 选中标记
                    text_block(if selected { "●" } else { "○" })
                        .foreground(if selected { BILI_PINK } else { TEXT_SECONDARY })
                        .font_size(14.0),
                    // 名称描述
                    vstack((
                        text_block(cdn.desc).font_size(14.0).foreground(TEXT_PRIMARY),
                        caption(cdn.host).foreground(TEXT_SECONDARY).font_size(11.0),
                    ))
                    .spacing(2.0),
                    // 测速结果
                    text_block(speed)
                        .font_size(13.0)
                        .foreground(TEXT_SECONDARY)
                        .horizontal_alignment(HorizontalAlignment::Right),
                ))
                .spacing(12.0),
            )
            .corner_radius(8.0)
            .background(if selected { SELECTED_BG } else { CARD_BG })
            .padding(12.0)
            .on_tapped(move || on_select(name.clone()))
            .into(),
        );
    }

    vstack((
        // 返回 + 标题
        hstack((
            button("← 返回").on_click(on_back),
            title("设置").font_size(18.0),
        ))
        .spacing(12.0),
        // 解码模式
        section_title("解码模式"),
        hstack((
            decode_option_row("硬件解码（默认）", crate::cdn::decode_mode() == "hw", {
                let cb = on_decode.clone();
                move || cb("hw".to_string())
            }),
            decode_option_row("软件解码", crate::cdn::decode_mode() == "sw", {
                let cb = on_decode.clone();
                move || cb("sw".to_string())
            }),
        ))
        .spacing(8.0),
        caption("切换后需重新进入视频详情页生效；软解 CPU 负载高，硬解优先")
            .foreground(TEXT_SECONDARY)
            .font_size(11.0)
            .wrap(),
        // 背景材质
        section_title("背景材质"),
        hstack((
            backdrop_option_row("Mica 云母", backdrop == BackdropOption::Mica, {
                let cb = on_backdrop.clone();
                move || cb(BackdropOption::Mica)
            }),
            backdrop_option_row("Mica Alt", backdrop == BackdropOption::MicaAlt, {
                let cb = on_backdrop.clone();
                move || cb(BackdropOption::MicaAlt)
            }),
            backdrop_option_row("Acrylic 亚克力", backdrop == BackdropOption::Acrylic, {
                let cb = on_backdrop.clone();
                move || cb(BackdropOption::Acrylic)
            }),
            backdrop_option_row("无", backdrop == BackdropOption::None, {
                let cb = on_backdrop.clone();
                move || cb(BackdropOption::None)
            }),
        ))
        .spacing(8.0),
        // CDN 加速
        section_title("CDN 加速"),
        caption("部分 CDN 可能失效，如无法播放请尝试切换；测速结果仅供参考（模拟加载视频流）")
            .foreground(TEXT_SECONDARY)
            .wrap(),
        // 测速按钮（进入页面自动测速一次，可手动重测）
        button(if testing { "测速中…" } else { "重新测速" })
            .background(if testing { TEXT_SECONDARY } else { BILI_PINK })
            .foreground(Color {
                a: 255,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            })
            .enabled(!testing)
            .on_click(on_test),
        // CDN 列表（滚动：固定高度，否则被视口裁剪）
        scroll_viewer(vstack(rows).spacing(8.0))
            .height(440.0)
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
            .padding(8.0),
    ))
    .spacing(12.0)
    .padding(16.0)
    .into()
}

fn section_title(text: &str) -> Element {
    text_block(text).font_size(15.0).bold().foreground(TEXT_PRIMARY).into()
}

fn decode_option_row(
    label: &str,
    selected: bool,
    on_click: impl Fn() + Clone + 'static,
) -> Element {
    border(
        text_block(if selected { format!("● {label}") } else { label.to_string() })
            .font_size(13.0)
            .foreground(if selected { BILI_PINK } else { TEXT_PRIMARY }),
    )
    .corner_radius(8.0)
    .background(if selected { SELECTED_BG } else { CARD_BG })
    .padding(10.0)
    .on_tapped(on_click)
    .into()
}

fn backdrop_option_row(
    label: &str,
    selected: bool,
    on_click: impl Fn() + Clone + 'static,
) -> Element {
    border(
        text_block(if selected { format!("● {label}") } else { label.to_string() })
            .font_size(13.0)
            .foreground(if selected { BILI_PINK } else { TEXT_PRIMARY }),
    )
    .corner_radius(8.0)
    .background(if selected { SELECTED_BG } else { CARD_BG })
    .padding(10.0)
    .on_tapped(on_click)
    .into()
}
