//! 设置页：CDN 选择与测速（参考 PiliPlus）
//! 纯渲染：状态在 app.rs（hooks 固定序列）。

use windows_reactor::*;

use crate::prefs::appearance::Appearance;
use crate::api::cdn;
use crate::ui::kit;

/// 测速结果格式化：<1 MB/s 按 KB/s 显示（整数），≥1 MB/s 按 MB/s 显示（1 位小数）。
fn fmt_speed(mbs: f64) -> String {
    if mbs < 1.0 {
        format!("{:.0} KB/s", mbs * 1024.0)
    } else {
        format!("{:.1} MB/s", mbs)
    }
}

#[allow(non_snake_case)]
fn BILI_PINK() -> Color {
    crate::prefs::theme::accent()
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
/// 卡片背景：全透明（材质透出），靠描边界定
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

/// 新库的 ComboBox / ToggleSwitch 已无 header 属性，统一「小字标题 + 控件」两段呈现。
fn labeled(label: &str, control: impl Into<View>) -> View {
    StackPanel::new()
        .spacing(4.0)
        .children((
            kit::caption(label)
                .foreground(TEXT_SECONDARY)
                .text_wrapping(TextWrapping::Wrap),
            control,
        ))
}

#[allow(clippy::too_many_arguments)]
pub fn settings_ui(
    speeds: &[(String, f64, f64)],
    testing: bool,
    on_multi_select: impl Fn(Vec<String>) + Clone + 'static,
    on_test: impl Fn() + Clone + 'static,
    current_appearance: Appearance,
    on_open_appearance: impl Fn() + Clone + 'static,
    prefer_qn: u64,
    on_prefer_qn: impl Fn(u64) + Clone + 'static,
    // 字体（系统枚举下拉）/ 主题色（预设 + 选色盘）/ 音质偏好
    // 字体下拉框保留（持久化仍有效），但新库删了 set_default_font_family，运行时不再应用
    accent_argb: u32,
    on_accent: impl Fn(u32) + Clone + 'static,
    audio_qn: u64,
    on_audio_qn: impl Fn(u64) + Clone + 'static,
    // 空降助手（SponsorBlock）
    sb: crate::prefs::sponsorblock::Settings,
    on_sb: impl Fn(crate::prefs::sponsorblock::Settings) + Clone + 'static,
    // 首页推荐算法（web/APP）
    feed_mode: u8,
    on_feed_mode: impl Fn(u8) + Clone + 'static,
) -> View {
    // 已选 CDN 名单：每行都要拿它判断选中态、并作为"点击后"的基线。原先每行都在
    // 闭包里 clone 一份 `Vec<String>`（20 行 = 每帧 20 次深拷贝），改用 Rc 共享
    // （行闭包只多一次引用计数；UI 单线程，Callback 也没有 Send 约束）。
    let selected_names = std::rc::Rc::new(cdn::current_names());

    let mut rows: Vec<View> = Vec::with_capacity(cdn::CDN_LIST.len());
    for cdn in cdn::CDN_LIST {
        // 多选：已选列表包含即选中（最多 MAX_CDN 个）。
        // 比较走 `as_str()`：`contains(&cdn.name.to_string())` 会为一次短字符串
        // 比较每行每帧分配一个 String。
        let selected = selected_names.iter().any(|n| n.as_str() == cdn.name);
        let speed = speeds
            .iter()
            .find(|(name, _, _)| name == cdn.name)
            .map(|(_, v, a)| format!("视 {} / 音 {}", fmt_speed(*v), fmt_speed(*a)))
            .unwrap_or_else(|| "-".to_string());
        let on_multi_select = on_multi_select.clone();
        rows.push(
            Border::new()
                .corner_radius(8.0)
                .background(if selected { SELECTED_BG } else { CARD_BG })
                .border_brush(if selected { BILI_PINK() } else { CARD_BORDER })
                .border_thickness(Thickness::uniform(1.0))
                .padding(12.0)
                // 用 `on_tapped`（Tapped 路由事件：按下与抬起都在同一元素内才算
                // 点击）。本行身处"内层 ScrollViewer + 外层整页"两层可滚动容器里，
                // 拖动滚动后抬手会被 `on_pointer_released` 判成点击（同 me.rs
                // 卡片/返回按钮的取舍）。
                .on_tapped({
                    // 切换选中态：点已选→移除；点未选→追加（超 MAX_CDN 则忽略）。
                    // 闭包内克隆，避免捕获可变状态（on_tapped 要求 Fn）。
                    let base = std::rc::Rc::clone(&selected_names);
                    // 命中名字用 `&'static str`（CDN_LIST 里的常量），点击时才分配 String
                    let name = cdn.name;
                    move || {
                        let mut cur = (*base).clone();
                        if let Some(pos) = cur.iter().position(|n| n.as_str() == name) {
                            cur.remove(pos);
                        } else if cur.len() < cdn::MAX_CDN {
                            cur.push(name.to_string());
                        }
                        on_multi_select(cur);
                    }
                })
                .content(
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(12.0)
                        .children((
                            // 选中标记（多选方框）
                            kit::text_block(if selected { "☑" } else { "☐" })
                                .foreground(if selected { BILI_PINK() } else { TEXT_SECONDARY })
                                .font_size(14.0),
                            // 名称描述
                            StackPanel::new()
                                .spacing(2.0)
                                .children((
                                    kit::text_block(cdn.desc).font_size(14.0).foreground(TEXT_PRIMARY),
                                    kit::caption(cdn.host).foreground(TEXT_SECONDARY).font_size(11.0),
                                )),
                            // 测速结果
                            kit::text_block(speed)
                                .font_size(13.0)
                                .foreground(TEXT_SECONDARY)
                                .horizontal_alignment(HorizontalAlignment::Right),
                        )),
                ),
        );
    }

    // 区块较多（>12 元组上限），用 Vec 组装
    let mut sections: Vec<View> = Vec::new();
    // 标题（返回按钮已移除：左侧导航栏可直接切回，返回按钮无意义）
    sections.push(kit::title("设置").font_size(18.0).into());
    // ===== 偏好画质（下拉；PiliPlus defaultVideoQa 同款档位）=====
    sections.push(section_title("偏好画质"));
    let qn_labels: Vec<String> = crate::prefs::playback::OPTIONS
        .iter()
        .map(|(_, l)| l.to_string())
        .collect();
    let qn_idx = crate::prefs::playback::OPTIONS
        .iter()
        .position(|(v, _)| *v == prefer_qn)
        .unwrap_or(4);
    sections.push(labeled(
        "打开视频优先使用所选画质（片源/权限不足时自动取最接近档）。选「自动」按网速自适应升降档；选固定档位则绝不自动切换，网络不足仅提示",
        ComboBox::new()
            .items_source(qn_labels)
            .selected_index(qn_idx)
            .on_selection_changed({
                // ⚠️ 防重入死循环（同音质下拉）：值相同则忽略
                let cb = on_prefer_qn.clone();
                let current = prefer_qn;
                move |i: Option<usize>| {
                    if let Some(i) = i {
                        if let Some((v, _)) = crate::prefs::playback::OPTIONS.get(i) {
                            if *v != current {
                                cb(*v);
                            }
                        }
                    }
                }
            })
            .horizontal_alignment(HorizontalAlignment::Stretch),
    ));
    // 解码策略：默认硬解（D3D11VA），打开失败自动回退软解（Erika 内建回退，
    // 无手动选项——用户要求策略自动化）
    // ===== 音质偏好（下拉；PiliPlus defaultAudioQa 同款档位）=====
    sections.push(section_title("音质偏好"));
    let audio_labels: Vec<String> = crate::prefs::audio::OPTIONS
        .iter()
        .map(|(_, l)| l.to_string())
        .collect();
    let audio_idx = crate::prefs::audio::OPTIONS
        .iter()
        .position(|(v, _)| *v == audio_qn)
        .unwrap_or(2);
    sections.push(labeled(
        "打开视频优先使用所选音质（片源不支持时自动取最接近档）",
        ComboBox::new()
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
                        if let Some((v, _)) = crate::prefs::audio::OPTIONS.get(i) {
                            if *v != current {
                                cb(*v);
                            }
                        }
                    }
                }
            })
            .horizontal_alignment(HorizontalAlignment::Stretch),
    ));
    // ===== 主题色（预设色板 + 选色盘）=====
    sections.push(section_title("主题色"));
    let preset_swatch = |(name, argb): &(&str, u32)| -> View {
        let selected = *argb == accent_argb;
        Border::new()
            .corner_radius(8.0)
            .background(CARD_BG)
            .border_brush(if selected { BILI_PINK() } else { CARD_BORDER })
            .border_thickness(Thickness::uniform(if selected { 2.0 } else { 1.0 }))
            .padding(8.0)
            // 同 CDN 行：色块点击用 `on_tapped`（拖动后抬手不算点击）
            .on_tapped({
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
                            .corner_radius(4.0)
                            .background(Color {
                                a: ((*argb >> 24) & 0xFF) as u8,
                                r: ((*argb >> 16) & 0xFF) as u8,
                                g: ((*argb >> 8) & 0xFF) as u8,
                                b: (*argb & 0xFF) as u8,
                            }),
                        kit::caption(*name).foreground(if selected { BILI_PINK() } else { TEXT_SECONDARY }),
                    )),
            )
    };
    sections.push(
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(10.0)
            .keyed_children(
                crate::prefs::theme::PRESETS
                    .iter()
                    .enumerate()
                    .map(|(i, p)| KeyedView::new(i as u64, preset_swatch(p))),
            ),
    );
    // 选色盘：弹窗（点"自定义颜色…"按钮打开，避免大色盘占满设置页）
    sections.push(
        Button::new()
            .on_click({
                let argb = accent_argb;
                move || crate::prefs::theme::open_color_picker_window(argb)
            })
            .horizontal_alignment(HorizontalAlignment::Left)
            .content("🎨 自定义颜色…"),
    );
    // ===== 空降助手（SponsorBlock）：片段跳过 =====
    sections.push(section_title("空降助手（跳过赞助/广告片段）"));
    // 总开关
    sections.push(labeled(
        "启用空降助手（播放时自动跳过片段）",
        ToggleSwitch::new()
            .is_on(sb.enabled)
            .on_toggled({
                let cb = on_sb.clone();
                let s = sb.clone();
                move |on: bool| {
                    let mut s2 = s.clone();
                    s2.enabled = on;
                    cb(s2);
                }
            })
            .horizontal_alignment(HorizontalAlignment::Left),
    ));
    // 最短片段时长 + Toast 开关 + 统计开关（一行三列）
    // 迁移注：新库 Grid 无 grid_column 行列附加属性，三列改用水平 StackPanel 排布。
    let min_options = [(0.0f64, "不限制"), (1.0, "1 秒"), (2.0, "2 秒"), (5.0, "5 秒")];
    let min_idx = min_options
        .iter()
        .position(|(v, _)| (v - sb.min_duration).abs() < 0.01)
        .unwrap_or(1);
    sections.push(
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(24.0)
            .children((
                labeled(
                    "最短片段时长（忽略短于此时长的片段）",
                    ComboBox::new()
                        .items_source(min_options.iter().map(|(_, l)| l.to_string()).collect::<Vec<_>>())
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
                        }),
                ),
                labeled(
                    "跳过 Toast",
                    ToggleSwitch::new().is_on(sb.show_toast).on_toggled({
                        let cb = on_sb.clone();
                        let s = sb.clone();
                        move |on: bool| {
                            let mut s2 = s.clone();
                            s2.show_toast = on;
                            cb(s2);
                        }
                    }),
                ),
                labeled(
                    "跳过统计上报",
                    ToggleSwitch::new().is_on(sb.track_stats).on_toggled({
                        let cb = on_sb.clone();
                        let s = sb.clone();
                        move |on: bool| {
                            let mut s2 = s.clone();
                            s2.track_stats = on;
                            cb(s2);
                        }
                    }),
                ),
            )),
    );
    // 各类别动作（两列下拉）
    sections.push(
        kit::caption("各类别动作")
            .foreground(TEXT_SECONDARY)
            .font_size(12.0)
            .into(),
    );
    let action_labels = ["禁用", "总是跳过", "跳过一次", "手动跳过"];
    let action_idx = |a: crate::prefs::sponsorblock::SegmentAction| -> usize {
        match a {
            crate::prefs::sponsorblock::SegmentAction::Disabled => 0,
            crate::prefs::sponsorblock::SegmentAction::AlwaysSkip => 1,
            crate::prefs::sponsorblock::SegmentAction::SkipOnce => 2,
            crate::prefs::sponsorblock::SegmentAction::ManualButton => 3,
        }
    };
    let cat_combo = |cat_idx: usize| -> View {
        let (cat, label, default_action) = crate::prefs::sponsorblock::CATEGORIES[cat_idx];
        let current = sb.actions.get(cat).copied().unwrap_or(default_action);
        labeled(
            label,
            ComboBox::new()
                // 直接喂静态数组：`IntoIterator<Item = &str>` 由 items_source
                // 内部转 String。原先这里每次调用（10 个类别 → 每帧 10 次）都要
                // 先 collect 一个 Vec<String> 再交出去。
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
                    // current 由外层 cat_combo 算出（当前类别动作，Copy），直接捕获
                    move |i: Option<usize>| {
                        if let Some(i) = i {
                            let a = match i {
                                1 => crate::prefs::sponsorblock::SegmentAction::AlwaysSkip,
                                2 => crate::prefs::sponsorblock::SegmentAction::SkipOnce,
                                3 => crate::prefs::sponsorblock::SegmentAction::ManualButton,
                                _ => crate::prefs::sponsorblock::SegmentAction::Disabled,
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
        )
    };
    let mut cat_rows: Vec<View> = Vec::new();
    for chunk in crate::prefs::sponsorblock::CATEGORIES.chunks(2) {
        let cells: Vec<KeyedView> = chunk
            .iter()
            .enumerate()
            .map(|(j, (cat, _, _))| {
                let idx = crate::prefs::sponsorblock::CATEGORIES
                    .iter()
                    .position(|(c, _, _)| *c == *cat)
                    .unwrap_or(0);
                KeyedView::new(j as u64, cat_combo(idx))
            })
            .collect();
        cat_rows.push(
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(24.0)
                .keyed_children(cells),
        );
    }
    for row in cat_rows {
        sections.push(row);
    }
    sections.push(
        kit::caption(format!(
            "用户 ID：{}　·　服务器：https://www.bsbsb.top（BilibiliSponsorBlock 社区）",
            if sb.user_id.is_empty() { "—" } else { &sb.user_id }
        ))
        .foreground(TEXT_SECONDARY)
        .font_size(11.0)
        .into(),
    );
    // ===== 首页推荐算法（web/APP 双通道，PiliPlus 同款）=====
    sections.push(section_title("首页推荐算法"));
    let fm_labels: Vec<String> = crate::prefs::feed_mode::options().iter().map(|(_, l)| l.to_string()).collect();
    let fm_idx = feed_mode as usize;
    sections.push(labeled(
        "切换首页推荐流数据源（web=WBI 签名网页接口；APP=移动端接口，内容源不同）",
        ComboBox::new()
            .items_source(fm_labels)
            .selected_index(fm_idx)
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
    // 外观：一行摘要 + 子页面入口。
    //
    // 材质有六种、外加两个滑块和两组胶囊，全铺在设置页里会把这一页撑得更长，
    // 也放不下拖动滑块时需要的实时预览——所以只留摘要，细节在独立窗口里。
    sections.push(section_title("外观"));
    sections.push(
        Grid::new()
            .columns([GridLength::STAR, GridLength::Auto])
            .column_spacing(12.0)
            .children((
                Border::new()
                    .grid_column(0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .content(
                        kit::text_block(current_appearance.summary())
                            .font_size(13.0)
                            .foreground(TEXT_SECONDARY)
                            .text_wrapping(TextWrapping::Wrap),
                    ),
                Button::new()
                    .grid_column(1)
                    .on_click(move || on_open_appearance())
                    .content("外观设置"),
            )),
    );
    // CDN 加速
    sections.push(section_title("CDN 加速（可多选，最多 3 个）"));
    sections.push(
        kit::caption("勾选多个源后播放将按快→慢自动择优，某源变慢/死亡时无缝切换到下一个并循环（缓存零丢失）；测速结果仅供参考（模拟加载视频流）")
            .foreground(TEXT_SECONDARY)
            .text_wrapping(TextWrapping::Wrap)
            .into(),
    );
    // 测速按钮（进入页面自动测速一次，可手动重测）
    sections.push(
        Button::new()
            .is_enabled(!testing)
            .on_click(on_test)
            .content(if testing { "测速中…" } else { "重新测速" }),
    );

    // 整页垂直滚动：设置区块多（空降助手/字体/主题色/画质/音质/CDN/背景），
    // 外层 ScrollViewer 包裹全部区块。⚠️ 必须用 grid STAR 行约束高度：
    // vstack（StackPanel）主轴不拉伸 → scroll_viewer 高度=内容 → 永不滚动。
    // 迁移注：新库 ScrollViewer / StackPanel 均无 padding，内边距改由 Border 提供；
    // 单子项落在 STAR 行/列，仍靠 Grid 收敛 ScrollViewer 高度。
    let scroller = ScrollViewer::new()
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            Border::new()
                .padding(16.0)
                .content(
                    StackPanel::new()
                        .spacing(12.0)
                        .children((
                            StackPanel::new().keyed_children(
                                sections
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, v)| KeyedView::new(i as u64, v)),
                            ),
                            // CDN 列表（内部滚动：固定高度）
                            ScrollViewer::new()
                                .height(440.0)
                                .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
                                .content(
                                    Border::new().padding(8.0).content(
                                        StackPanel::new().spacing(8.0).keyed_children(
                                            rows.into_iter()
                                                .enumerate()
                                                .map(|(i, v)| KeyedView::new(i as u64, v)),
                                        ),
                                    ),
                                ),
                        )),
                ),
        );
    Grid::new()
        .rows([GridLength::STAR])
        .columns([GridLength::STAR])
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .children((scroller,))
}

fn section_title(text: &str) -> View {
    kit::text_block(text)
        .font_size(15.0)
        .font_weight(FontWeight::BOLD)
        .foreground(TEXT_PRIMARY)
        .into()
}

/// 关于页（模仿 WinUI Gallery About 页风格）：
/// 大标题 + 版本徽标 → 项目描述 → 技术栈卡片 → 支持方式（二维码占位）。
/// 纯渲染；返回回调由 app.rs 提供（回到设置页）。
pub fn about_ui(on_back: impl Fn() + Clone + 'static) -> View {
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
    let mut cards: Vec<View> = Vec::new();
    for (name, role, desc) in stack_items {
        cards.push(
            Border::new()
                .corner_radius(8.0)
                .background(CARD_BG)
                .border_brush(CARD_BORDER)
                .border_thickness(Thickness::uniform(1.0))
                .padding(14.0)
                .content(
                    StackPanel::new()
                        .spacing(4.0)
                        .children((
                            kit::text_block(name)
                                .font_size(17.0)
                                .font_weight(FontWeight::BOLD)
                                .foreground(TEXT_PRIMARY),
                            kit::caption(role).foreground(BILI_PINK()).font_size(12.0),
                            kit::text_block(desc)
                                .font_size(13.5)
                                .foreground(TEXT_SECONDARY)
                                .text_wrapping(TextWrapping::Wrap),
                        )),
                ),
        );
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
        qr_cards.push(
            Border::new()
                .corner_radius(8.0)
                .background(CARD_BG)
                .border_brush(CARD_BORDER)
                .border_thickness(Thickness::uniform(1.0))
                .padding(14.0)
                .content(
                    StackPanel::new()
                        .spacing(8.0)
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .children((
                            // 占位区：160x160 虚线框语义——WinUI 无 dashed 边框，用
                            // 低对比底色 + 居中提示文字表达"待补充"
                            Border::new()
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
                                .vertical_alignment(VerticalAlignment::Center)
                                .content(
                                    StackPanel::new()
                                        .spacing(4.0)
                                        .children((
                                            kit::text_block("＋").font_size(28.0).foreground(TEXT_SECONDARY),
                                            kit::caption(file_hint)
                                                .foreground(TEXT_SECONDARY)
                                                .font_size(10.0),
                                        )),
                                ),
                            kit::caption(label).foreground(TEXT_PRIMARY).font_size(12.0),
                        )),
                ),
        );
    }

    ScrollViewer::new().content(
        Border::new()
            .padding(24.0)
            .content(
                StackPanel::new()
                    .spacing(14.0)
                    .children((
                        // ---- 返回栏 ----
                        Button::new().on_click(on_back).content("‹ 返回设置"),
                        // ---- Hero（Gallery 大标题风格）：版本号内联在名字后，无边框胶囊 ----
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(10.0)
                            .children((
                                kit::text_block("Bili-rs")
                                    .font_size(32.0)
                                    .font_weight(FontWeight::BOLD)
                                    .foreground(TEXT_PRIMARY),
                                kit::text_block(format!("v{version}"))
                                    .font_size(15.0)
                                    .foreground(BILI_PINK()),
                            )),
                        kit::text_block(
                            "第三方 B 站 Windows 桌面客户端。原生 WinUI 3 外壳 + 原生播放内核：\
                             首页推荐流、视频详情、弹幕播放器、搜索、直播、扫码登录，\
                             全部本地渲染，无网页壳子。",
                        )
                        .font_size(15.0)
                        .foreground(TEXT_SECONDARY)
                        .text_wrapping(TextWrapping::Wrap),
                        // ---- 技术栈 ----
                        kit::text_block("技术栈")
                            .font_size(18.0)
                            .font_weight(FontWeight::BOLD)
                            .foreground(TEXT_PRIMARY),
                        wrap_panel(cards),
                        // ---- 支持与交流 ----
                        StackPanel::new()
                            .spacing(2.0)
                            .children((
                                kit::text_block("支持与交流")
                                    .font_size(18.0)
                                    .font_weight(FontWeight::BOLD)
                                    .foreground(TEXT_PRIMARY),
                                kit::caption("扫码支持开发者 / 加入交流群（二维码待补充）")
                                    .foreground(TEXT_SECONDARY)
                                    .font_size(11.5),
                            )),
                        wrap_panel(qr_cards),
                        // ---- 页脚 ----
                        kit::caption(format!("Bili-rs v{version} · 用 Rust 与 ❤ 构建"))
                            .foreground(TEXT_SECONDARY)
                            .font_size(11.0)
                            .horizontal_alignment(HorizontalAlignment::Center),
                    )),
            ),
    )
}

/// 简易 wrap 面板：按窗口宽度把卡片排成多行（GridView 语义的最小实现）。
/// cards 元素宽度不定（技术栈卡片）/固定 178（二维码卡），用通用 3 列近似；
/// 后续如需精确流式布局可换 ItemsControl+WrapPanel（reactor 暂未暴露）。
fn wrap_panel(cards: Vec<View>) -> View {
    const PER_ROW: usize = 3;
    let mut grid_rows: Vec<View> = Vec::new();
    for chunk in cards.chunks(PER_ROW) {
        grid_rows.push(
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(12.0)
                .keyed_children(
                    chunk
                        .iter()
                        .cloned()
                        .enumerate()
                        .map(|(j, v)| KeyedView::new(j as u64, v)),
                ),
        );
    }
    StackPanel::new()
        .spacing(12.0)
        .keyed_children(grid_rows.into_iter().enumerate().map(|(i, v)| KeyedView::new(i as u64, v)))
}
