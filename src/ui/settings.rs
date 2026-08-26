//! 设置页：CDN 选择与测速（参考 PiliPlus）
//! 纯渲染：状态在 app.rs（hooks 固定序列）。

use windows_reactor::*;

use crate::cdn;

/// 背景材质选项
#[derive(Clone, Copy, PartialEq)]
pub enum BackdropOption {
    Mica,
    MicaAlt,
    Acrylic,
    None,
}

#[allow(non_snake_case)]
fn BILI_PINK() -> Color {
    crate::theme::accent()
}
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
const SELECTED_BG: Color = Color {
    a: 40,
    r: 0xFB,
    g: 0x72,
    b: 0x99,
};

#[allow(clippy::too_many_arguments)]
pub fn settings_ui(
    speeds: &[(String, f64)],
    testing: bool,
    on_select: impl Fn(String) + Clone + 'static,
    on_test: impl Fn() + Clone + 'static,
    backdrop: BackdropOption,
    on_backdrop: impl Fn(BackdropOption) + Clone + 'static,
    prefer_qn: u64,
    on_prefer_qn: impl Fn(u64) + Clone + 'static,
    // 字体（系统枚举下拉）/ 主题色（预设 + 选色盘）/ 音质偏好
    font_name: String,
    on_font: impl Fn(String) + Clone + 'static,
    accent_argb: u32,
    on_accent: impl Fn(u32) + Clone + 'static,
    audio_qn: u64,
    on_audio_qn: impl Fn(u64) + Clone + 'static,
    // 空降助手（SponsorBlock）
    sb: crate::sponsorblock::Settings,
    on_sb: impl Fn(crate::sponsorblock::Settings) + Clone + 'static,
    // 首页推荐算法（web/APP）
    feed_mode: u8,
    on_feed_mode: impl Fn(u8) + Clone + 'static,
) -> Element {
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
                        .foreground(if selected { BILI_PINK() } else { TEXT_SECONDARY })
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
            .border_brush(if selected { BILI_PINK() } else { CARD_BORDER })
            .border_thickness(Thickness::uniform(1.0))
            .padding(12.0)
            .on_tapped(move || on_select(name.clone()))
            .into(),
        );
    }

    // 区块较多（>12 元组上限），用 Vec 组装
    let mut sections: Vec<Element> = Vec::new();
    // 标题（返回按钮已移除：左侧导航栏可直接切回，返回按钮无意义）
    sections.push(title("设置").font_size(18.0).into());
    // ===== 偏好画质（下拉；PiliPlus defaultVideoQa 同款档位）=====
    sections.push(section_title("偏好画质"));
    let qn_labels: Vec<String> = crate::playback_pref::OPTIONS
        .iter()
        .map(|(_, l)| l.to_string())
        .collect();
    let qn_idx = crate::playback_pref::OPTIONS
        .iter()
        .position(|(v, _)| *v == prefer_qn)
        .unwrap_or(4) as i32;
    sections.push(
        ComboBox::new(qn_labels)
            .selected_index(qn_idx)
            .header("打开视频优先使用所选画质（片源/权限不足时自动取最接近档）；不会随网络波动自动切换")
            .on_selection_changed({
                // ⚠️ 防重入死循环（同音质下拉）：值相同则忽略
                let cb = on_prefer_qn.clone();
                let current = prefer_qn;
                move |i: i32| {
                    if i < 0 {
                        return;
                    }
                    if let Some((v, _)) = crate::playback_pref::OPTIONS.get(i as usize) {
                        if *v != current {
                            cb(*v);
                        }
                    }
                }
            })
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into(),
    );
    // 解码策略：默认硬解（D3D11VA），打开失败自动回退软解（Erika 内建回退，
    // 无手动选项——用户要求策略自动化）
    // ===== 音质偏好（下拉；PiliPlus defaultAudioQa 同款档位）=====
    sections.push(section_title("音质偏好"));
    let audio_labels: Vec<String> = crate::audio_pref::OPTIONS
        .iter()
        .map(|(_, l)| l.to_string())
        .collect();
    let audio_idx = crate::audio_pref::OPTIONS
        .iter()
        .position(|(v, _)| *v == audio_qn)
        .unwrap_or(2) as i32;
    sections.push(
        ComboBox::new(audio_labels)
            .selected_index(audio_idx)
            .header("打开视频优先使用所选音质（片源不支持时自动取最接近档）")
            .on_selection_changed({
                // ⚠️ 防重入死循环：创建时设置 selected_index 会触发
                // SelectionChanged → bump 状态 → 整页重渲染 → ComboBox 重建
                // → 再次触发……值相同则忽略，断开循环
                let cb = on_audio_qn.clone();
                let current = audio_qn;
                move |i: i32| {
                    if i < 0 {
                        return;
                    }
                    if let Some((v, _)) = crate::audio_pref::OPTIONS.get(i as usize) {
                        if *v != current {
                            cb(*v);
                        }
                    }
                }
            })
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into(),
    );
    // ===== 全局字体（系统字体枚举下拉；FontFamily 继承 → 即时全窗口生效）=====
    sections.push(section_title("全局字体"));
    let fonts = crate::theme::system_fonts();
    let font_idx = fonts.iter().position(|f| *f == font_name).unwrap_or(0) as i32;
    sections.push(
        ComboBox::new(fonts.iter().map(|s| s.clone()).collect::<Vec<String>>())
            .selected_index(font_idx)
            .header("选择系统已安装的字体（立即生效）")
            .on_selection_changed({
                // ⚠️ 防重入死循环（同音质下拉）：值相同则忽略
                let cb = on_font.clone();
                let current = font_name.clone();
                let fonts2 = fonts.clone();
                move |i: i32| {
                    if i < 0 {
                        return;
                    }
                    if let Some(name) = fonts2.get(i as usize) {
                        if *name != current {
                            cb(name.clone());
                        }
                    }
                }
            })
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into(),
    );
    // ===== 主题色（预设色板 + 选色盘）=====
    sections.push(section_title("主题色"));
    let preset_swatch = |(name, argb): &(&str, u32)| -> Element {
        let selected = *argb == accent_argb;
        border(
            vstack((
                border(Element::Empty)
                    .width(40.0)
                    .height(24.0)
                    .corner_radius(4.0)
                    .background(Color {
                        a: ((*argb >> 24) & 0xFF) as u8,
                        r: ((*argb >> 16) & 0xFF) as u8,
                        g: ((*argb >> 8) & 0xFF) as u8,
                        b: (*argb & 0xFF) as u8,
                    }),
                caption(*name).foreground(if selected { BILI_PINK() } else { TEXT_SECONDARY }),
            ))
            .spacing(4.0)
            .horizontal_alignment(HorizontalAlignment::Center),
        )
        .corner_radius(8.0)
        .background(CARD_BG)
        .border_brush(if selected { BILI_PINK() } else { CARD_BORDER })
        .border_thickness(Thickness::uniform(if selected { 2.0 } else { 1.0 }))
        .padding(8.0)
        .on_tapped({
            let cb = on_accent.clone();
            let argb = *argb;
            move || cb(argb)
        })
        .into()
    };
    sections.push(
        hstack(crate::theme::PRESETS.iter().map(preset_swatch).collect::<Vec<Element>>())
            .spacing(10.0)
            .into(),
    );
    // 选色盘：弹窗（点"自定义颜色…"按钮打开，避免大色盘占满设置页）
    sections.push(
        button("🎨 自定义颜色…")
            .subtle()
            .on_tapped({
                let argb = accent_argb;
                move || crate::theme::open_color_picker_window(argb)
            })
            .horizontal_alignment(HorizontalAlignment::Left)
            .into(),
    );
    // 恢复默认字体（选到不兼容字体时的快速恢复路径）
    sections.push(
        button("↺ 恢复默认字体")
            .subtle()
            .on_tapped({
                let cb = on_font.clone();
                move || cb("微软雅黑".to_string())
            })
            .horizontal_alignment(HorizontalAlignment::Left)
            .into(),
    );
    // ===== 空降助手（SponsorBlock）：片段跳过 =====
    sections.push(section_title("空降助手（跳过赞助/广告片段）"));
    // 总开关
    sections.push(
        ToggleSwitch::new(sb.enabled)
            .header("启用空降助手（播放时自动跳过片段）")
            .on_toggled({
                let cb = on_sb.clone();
                let s = sb.clone();
                move |on| {
                    let mut s2 = s.clone();
                    s2.enabled = on;
                    cb(s2);
                }
            })
            .horizontal_alignment(HorizontalAlignment::Left)
            .into(),
    );
    // 最短片段时长 + Toast 开关 + 统计开关（一行三列）
    let min_options = [(0.0f64, "不限制"), (1.0, "1 秒"), (2.0, "2 秒"), (5.0, "5 秒")];
    let min_idx = min_options
        .iter()
        .position(|(v, _)| (v - sb.min_duration).abs() < 0.01)
        .unwrap_or(1) as i32;
    sections.push(
        grid((
            ComboBox::new(min_options.iter().map(|(_, l)| l.to_string()).collect::<Vec<_>>())
                .selected_index(min_idx)
                .header("最短片段时长（忽略短于此时长的片段）")
                .on_selection_changed({
                    let cb = on_sb.clone();
                    let sb_base = sb.clone();
                    move |i: i32| {
                        if i >= 0 {
                            if let Some((v, _)) = min_options.get(i as usize) {
                                let mut s2 = sb_base.clone();
                                s2.min_duration = *v;
                                cb(s2);
                            }
                        }
                    }
                })
                .grid_column(0),
            ToggleSwitch::new(sb.show_toast)
                .header("跳过 Toast")
                .on_toggled({
                    let cb = on_sb.clone();
                    let s = sb.clone();
                    move |on| {
                        let mut s2 = s.clone();
                        s2.show_toast = on;
                        cb(s2);
                    }
                })
                .grid_column(1),
            ToggleSwitch::new(sb.track_stats)
                .header("跳过统计上报")
                .on_toggled({
                    let cb = on_sb.clone();
                    let s = sb.clone();
                    move |on| {
                        let mut s2 = s.clone();
                        s2.track_stats = on;
                        cb(s2);
                    }
                })
                .grid_column(2),
        ))
        .columns([GridLength::STAR, GridLength::Auto, GridLength::Auto])
        .column_spacing(24.0)
        .into(),
    );
    // 各类别动作（两列下拉）
    sections.push(caption("各类别动作").foreground(TEXT_SECONDARY).font_size(12.0).into());
    let action_labels = ["禁用", "总是跳过", "跳过一次", "手动跳过"];
    let action_idx = |a: crate::sponsorblock::SegmentAction| -> i32 {
        match a {
            crate::sponsorblock::SegmentAction::Disabled => 0,
            crate::sponsorblock::SegmentAction::AlwaysSkip => 1,
            crate::sponsorblock::SegmentAction::SkipOnce => 2,
            crate::sponsorblock::SegmentAction::ManualButton => 3,
        }
    };
    let cat_combo = |cat_idx: usize| -> Element {
        let (cat, label, default_action) = crate::sponsorblock::CATEGORIES[cat_idx];
        let current = sb.actions.get(cat).copied().unwrap_or(default_action);
        ComboBox::new(action_labels.iter().map(|s| s.to_string()).collect::<Vec<_>>())
            .selected_index(action_idx(current))
            .header(label)
            .on_selection_changed({
                let cb = on_sb.clone();
                let s = sb.clone();
                let cat = cat.to_string();
                move |i: i32| {
                    if i >= 0 {
                        let a = match i {
                            1 => crate::sponsorblock::SegmentAction::AlwaysSkip,
                            2 => crate::sponsorblock::SegmentAction::SkipOnce,
                            3 => crate::sponsorblock::SegmentAction::ManualButton,
                            _ => crate::sponsorblock::SegmentAction::Disabled,
                        };
                        let mut s2 = s.clone();
                        s2.actions.insert(cat.clone(), a);
                        cb(s2);
                    }
                }
            })
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into()
    };
    let mut cat_rows: Vec<Element> = Vec::new();
    for chunk in crate::sponsorblock::CATEGORIES.chunks(2) {
        let mut cells: Vec<Element> = chunk
            .iter()
            .enumerate()
            .map(|(j, (cat, _, _))| {
                let idx = crate::sponsorblock::CATEGORIES
                    .iter()
                    .position(|(c, _, _)| *c == *cat)
                    .unwrap_or(0);
                border(cat_combo(idx))
                    .grid_column(j as i32)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .into()
            })
            .collect();
        if cells.len() == 1 {
            cells.push(
                border(Element::Empty)
                    .grid_column(1)
                    .into(),
            );
        }
        cat_rows.push(
            grid(cells)
                .columns([GridLength::STAR, GridLength::STAR])
                .column_spacing(24.0)
                .into(),
        );
    }
    for row in cat_rows {
        sections.push(row);
    }
    sections.push(
        caption(format!(
            "用户 ID：{}　·　服务器：https://www.bsbsb.top（BilibiliSponsorBlock 社区）",
            if sb.user_id.is_empty() { "—" } else { &sb.user_id }
        ))
        .foreground(TEXT_SECONDARY)
        .font_size(11.0)
        .into(),
    );
    // ===== 首页推荐算法（web/APP 双通道，PiliPlus 同款）=====
    sections.push(section_title("首页推荐算法"));
    let fm_labels: Vec<String> = crate::feed_mode::options().iter().map(|(_, l)| l.to_string()).collect();
    let fm_idx = feed_mode as i32;
    sections.push(
        ComboBox::new(fm_labels)
            .selected_index(fm_idx)
            .header("切换首页推荐流数据源（web=WBI 签名网页接口；APP=移动端接口，内容源不同）")
            .on_selection_changed({
                let cb = on_feed_mode.clone();
                move |i: i32| {
                    if i >= 0 {
                        cb(i as u8);
                    }
                }
            })
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into(),
    );
    // 背景材质
    sections.push(section_title("背景材质"));
    sections.push(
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
        .spacing(8.0)
        .into(),
    );
    // CDN 加速
    sections.push(section_title("CDN 加速"));
    sections.push(
        caption("部分 CDN 可能失效，如无法播放请尝试切换；测速结果仅供参考（模拟加载视频流）")
            .foreground(TEXT_SECONDARY)
            .wrap()
            .into(),
    );
    // 测速按钮（进入页面自动测速一次，可手动重测）
    sections.push(
        button(if testing { "测速中…" } else { "重新测速" })
            .background(if testing { TEXT_SECONDARY } else { BILI_PINK() })
            .foreground(Color {
                a: 255,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            })
            .enabled(!testing)
            .on_click(on_test)
            .into(),
    );

    // 整页垂直滚动：设置区块多（空降助手/字体/主题色/画质/音质/CDN/背景），
    // 外层 ScrollViewer 包裹全部区块。⚠️ 必须用 grid STAR 行约束高度：
    // vstack（StackPanel）主轴不拉伸 → scroll_viewer 高度=内容 → 永不滚动。
    let scroller = scroll_viewer(vstack((
        vstack(sections).spacing(12.0),
        // CDN 列表（内部滚动：固定高度）
        scroll_viewer(vstack(rows).spacing(8.0))
            .height(440.0)
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
            .padding(8.0),
    ))
    .spacing(12.0))
    .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
    .padding(16.0)
    .horizontal_alignment(HorizontalAlignment::Stretch);
    grid((border(scroller).grid_row(0).grid_column(0),))
        .rows([GridLength::STAR])
        .columns([GridLength::STAR])
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .into()
}

fn section_title(text: &str) -> Element {
    text_block(text).font_size(15.0).bold().foreground(TEXT_PRIMARY).into()
}

fn backdrop_option_row(
    label: &str,
    selected: bool,
    on_click: impl Fn() + Clone + 'static,
) -> Element {
    border(
        text_block(if selected { format!("● {label}") } else { label.to_string() })
            .font_size(13.0)
            .foreground(if selected { BILI_PINK() } else { TEXT_PRIMARY }),
    )
    .corner_radius(8.0)
    .background(if selected { SELECTED_BG } else { CARD_BG })
    .border_brush(if selected { BILI_PINK() } else { CARD_BORDER })
    .border_thickness(Thickness::uniform(1.0))
    .padding(10.0)
    .on_tapped(on_click)
    .into()
}

/// 关于页（模仿 WinUI Gallery About 页风格）：
/// 大标题 + 版本徽标 → 项目描述 → 技术栈卡片 → 支持方式（二维码占位）。
/// 纯渲染；返回回调由 app.rs 提供（回到设置页）。
pub fn about_ui(on_back: impl Fn() + Clone + 'static) -> Element {
    let version = env!("CARGO_PKG_VERSION");

    // ---- 技术栈卡片（Gallery "Dependencies" 卡片风格：圆角 + 细描边 + 名称/说明）----
    let stack_items: [(&str, &str, &str); 6] = [
        ("Rust 2024", "核心语言", "内存安全 + 零成本抽象，全栈 Rust 实现"),
        ("windows-reactor", "UI 框架", "React 风格声明式 WinUI 3（Fluent Design）"),
        ("Erika", "播放内核", "wgpu/DXGI 渲染、FFmpeg 解码、弹幕 GPU 合成、libass 字幕"),
        ("bpi-rs", "API 客户端", "B 站接口封装：WBI 签名、AppSigner、Cookie 会话"),
        ("Tokio", "异步运行时", "服务层网络 IO（per-call runtime，UI 线程零阻塞）"),
        ("Fluent Design", "视觉体系", "Mica/Acrylic 背景材质、深浅色主题跟随系统"),
    ];
    let mut cards: Vec<Element> = Vec::new();
    for (name, role, desc) in stack_items {
        cards.push(
            border(
                vstack((
                    text_block(name).font_size(17.0).bold().foreground(TEXT_PRIMARY),
                    caption(role).foreground(BILI_PINK()).font_size(12.0),
                    text_block(desc)
                        .font_size(13.5)
                        .foreground(TEXT_SECONDARY)
                        .wrap(),
                ))
                .spacing(4.0),
            )
            .corner_radius(8.0)
            .background(CARD_BG)
            .border_brush(CARD_BORDER)
            .border_thickness(Thickness::uniform(1.0))
            .padding(14.0)
            .into(),
        );
    }

    // ---- 二维码占位（后续替换为真实图片 Image 即可）----
    let qr_slots: [(&str, &str); 4] = [
        ("微信收款码", "sponsor_wechat.png"),
        ("支付宝收款码", "sponsor_alipay.png"),
        ("微信群二维码", "group_wechat.png"),
        ("QQ 群二维码", "group_qq.png"),
    ];
    let mut qr_cards: Vec<Element> = Vec::new();
    for (label, file_hint) in qr_slots {
        qr_cards.push(
            border(
                vstack((
                    // 占位区：160x160 虚线框语义——WinUI 无 dashed 边框，用
                    // 低对比底色 + 居中提示文字表达"待补充"
                    border(
                        vstack((
                            text_block("＋").font_size(28.0).foreground(TEXT_SECONDARY),
                            caption(file_hint).foreground(TEXT_SECONDARY).font_size(10.0),
                        ))
                        .spacing(4.0),
                    )
                    .corner_radius(8.0)
                    .background(Color {
                        a: 0x28,
                        r: 0xFF,
                        g: 0xFF,
                        b: 0xFF,
                    })
                    .width(150.0)
                    .height(150.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center),
                    caption(label).foreground(TEXT_PRIMARY).font_size(12.0),
                ))
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Center),
            )
            .corner_radius(8.0)
            .background(CARD_BG)
            .border_brush(CARD_BORDER)
            .border_thickness(Thickness::uniform(1.0))
            .padding(14.0)
            .into(),
        );
    }

    scroll_viewer(
        vstack((
            // ---- 返回栏 ----
            hstack((button("‹ 返回设置").subtle().on_click(on_back),))
                .spacing(8.0),
            // ---- Hero（Gallery 大标题风格）：版本号内联在名字后，无边框胶囊 ----
            hstack((
                text_block("Bili-rs")
                    .font_size(32.0)
                    .bold()
                    .foreground(TEXT_PRIMARY),
                text_block(format!("v{version}"))
                    .font_size(15.0)
                    .foreground(BILI_PINK()),
            ))
            .spacing(10.0),
            text_block(
                "第三方 B 站 Windows 桌面客户端。原生 WinUI 3 外壳 + 原生播放内核：\
                 首页推荐流、视频详情、弹幕播放器、搜索、直播、扫码登录，\
                 全部本地渲染，无网页壳子。",
            )
            .font_size(15.0)
            .foreground(TEXT_SECONDARY)
            .wrap(),
            // ---- 技术栈 ----
            text_block("技术栈").font_size(18.0).bold().foreground(TEXT_PRIMARY),
            wrap_panel(cards),
            // ---- 支持与交流 ----
            vstack((
                text_block("支持与交流")
                    .font_size(18.0)
                    .bold()
                    .foreground(TEXT_PRIMARY),
                caption("扫码支持开发者 / 加入交流群（二维码待补充）")
                    .foreground(TEXT_SECONDARY)
                    .font_size(11.5),
            ))
            .spacing(2.0),
            wrap_panel(qr_cards),
            // ---- 页脚 ----
            caption(format!("Bili-rs v{version} · 用 Rust 与 ❤ 构建"))
                .foreground(TEXT_SECONDARY)
                .font_size(11.0)
                .horizontal_alignment(HorizontalAlignment::Center),
        ))
        .spacing(14.0)
        .padding(24.0),
    )
    .into()
}

/// 简易 wrap 面板：按窗口宽度把卡片排成多行（GridView 语义的最小实现）。
/// cards 元素宽度不定（技术栈卡片）/固定 178（二维码卡），用通用 3 列近似；
/// 后续如需精确流式布局可换 ItemsControl+WrapPanel（reactor 暂未暴露）。
fn wrap_panel(cards: Vec<Element>) -> Element {
    const PER_ROW: usize = 3;
    let mut grid_rows: Vec<Element> = Vec::new();
    for chunk in cards.chunks(PER_ROW) {
        grid_rows.push(hstack(chunk.to_vec()).spacing(12.0).into());
    }
    vstack(grid_rows).spacing(12.0).into()
}
