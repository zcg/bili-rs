//! 「外观」设置窗口：背景材质 / 材质浓度 / 背景透明度 / 窗口圆角。
//!
//! 做成独立窗口而不是设置页里的一个区块：这里有两个滑块，塞进已经很长的
//! 设置页只能挤成一条，也放不下拖动时需要的实时预览。
//!
//! 所有改动**立即** `appearance::set(..)`——没有"应用"按钮。`set` 会广播给
//! 包括本窗口在内的每一个窗口，所以拖滑块时主窗口、播放器窗口的材质是跟手的。

use windows_reactor::*;

use crate::prefs::appearance::{self, Appearance, Corner, Material};
use crate::ui::kit;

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
/// 未选中胶囊：几乎透明，只靠描边界定（材质透出来才好看）
const CHIP_BG: Color = Color {
    a: 0,
    r: 0,
    g: 0,
    b: 0,
};
const CHIP_BORDER: Color = Color {
    a: 40,
    r: 0xFF,
    g: 0xFF,
    b: 0xFF,
};
const SELECTED_BG: Color = Color {
    a: 48,
    r: 0xFB,
    g: 0x72,
    b: 0x99,
};

#[derive(Clone)]
pub enum AppearanceMsg {
    SetMaterial(Material),
    SetIntensity(f64),
    SetOpacity(f64),
    SetCorner(Corner),
    /// 外观被改动了（本窗口、设置页或任何别的窗口发起）。
    ///
    /// 本窗口自己拖滑块也会收到：`update` 里什么都不做，`view()` 会重新读全局
    /// 状态。受控的 `Slider::value` 必须每拍都声明当前值，所以这次重绘不是浪费
    /// ——没有它，滑块会停在拖动过程中的中间值上。
    Changed,
}

pub struct AppearanceWindow;

impl Component for AppearanceWindow {
    type Input = ();
    type Message = AppearanceMsg;

    fn create(_input: &(), cx: &ComponentContext<Self>) -> Self {
        let tx = cx.sender();
        // 用 `subscribe_checked` 并直接返回 `send` 的结果：本窗口关了之后 sender
        // 送不出去，这条订阅会被 `notify_subscribers` 清掉，不会永久残留。
        appearance::subscribe_checked(move || tx.send(AppearanceMsg::Changed));
        Self
    }

    fn update(&mut self, msg: AppearanceMsg, _cx: &ComponentContext<Self>) {
        let current = appearance::get();
        let next = match msg {
            AppearanceMsg::Changed => return,
            AppearanceMsg::SetMaterial(material) => Appearance { material, ..current },
            AppearanceMsg::SetIntensity(intensity) => Appearance {
                intensity,
                ..current
            },
            AppearanceMsg::SetOpacity(opacity) => Appearance {
                opacity,
                ..current
            },
            AppearanceMsg::SetCorner(corner) => Appearance { corner, ..current },
        };
        appearance::set(next);
    }

    fn view(&self, _input: &(), cx: &mut ViewContext<Self>) -> View {
        cx.window_title("外观");
        let current = appearance::get();
        cx.window_visuals(current.apply(WindowVisuals::new().client_size(540.0, 640.0)));

        let sender = cx.sender();
        // 每行带一个**语义** key，而不是列表下标。行数随材质变化：亚克力两个
        // 滑块、云母只剩浓度、纯色只剩透明度、无材质一个都没有——用下标当 key
        // 时，中间少一行会让后面所有行的 key 整体平移，同一把 key 于是指向另一种
        // 节点（Grid ↔ TextBlock），reactor 对 kind 不匹配只能整行替换重建
        // （`planner/view.rs` 的 `replace_planned_view`），切换材质那一帧各行就会
        // 串味 / 重建。语义 key 与行内容一一对应，行出现或消失都不影响其它行的
        // 身份。
        let mut sections: Vec<(&'static str, View)> = Vec::new();

        // ---- 背景材质：两行三列 ----
        sections.push(("materials-title", section_title("背景材质")));
        let chips: Vec<View> = Material::ALL
            .iter()
            .map(|material| {
                let material = *material;
                let sender = sender.clone();
                chip(
                    material.label(),
                    material == current.material,
                    move || {
                        let _ = sender.send(AppearanceMsg::SetMaterial(material));
                    },
                )
            })
            .collect();
        sections.push(("materials", chip_grid(chips, 3)));

        // ---- 两个滑块：按材质决定谁有意义 ----
        //
        // 云母没有独立的 alpha 通道可放，所以浓度只在云母/亚克力下出现；
        // 纯色用透明度当不透明度，所以它只在纯色/亚克力下出现。不显示的
        // 滑块不是"灰掉"，而是整行不出现——一个对当前材质毫无作用的滑块
        // 留着只会让人以为它该有效果。
        if current.material.uses_intensity() {
            sections.push((
                "intensity",
                slider_row("材质浓度", current.intensity_norm(), {
                    let sender = sender.clone();
                    move |value| {
                        let _ = sender.send(AppearanceMsg::SetIntensity(value));
                    }
                }),
            ));
        }
        if current.material.uses_opacity() {
            sections.push((
                "opacity",
                slider_row("背景透明度", current.opacity_norm(), {
                    let sender = sender.clone();
                    move |value| {
                        let _ = sender.send(AppearanceMsg::SetOpacity(value));
                    }
                }),
            ));
        }

        // ---- 窗口圆角 ----
        sections.push(("corners-title", section_title("窗口圆角")));
        let corners: Vec<View> = Corner::ALL
            .iter()
            .map(|corner| {
                let corner = *corner;
                let sender = sender.clone();
                chip(corner.label(), corner == current.corner, move || {
                    let _ = sender.send(AppearanceMsg::SetCorner(corner));
                })
            })
            .collect();
        sections.push(("corners", chip_grid(corners, 3)));

        sections.push((
            "note",
            kit::caption(
                "材质的浓度与透明度由系统的合成控制器实时调节，改动立即生效并同步到所有已打开的窗口。\
                 云母 / 亚克力的通透效果需要系统开启「透明效果」；窗口圆角只有 4px 与 8px 两档，\
                 系统不提供更大的窗口圆角。",
            )
            .foreground(TEXT_SECONDARY)
            .text_wrapping(TextWrapping::Wrap)
            .into(),
        ));

        // 整页滚动：必须用 grid STAR 行约束高度，vstack 主轴不拉伸会让
        // ScrollViewer 高度等于内容高度、永远滚不动（设置页同款处理）。
        let scroller = ScrollViewer::new()
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .content(
                Border::new().padding(20.0).content(
                    StackPanel::new().spacing(14.0).keyed_children(
                        sections
                            .into_iter()
                            .map(|(key, view)| KeyedView::new(key, view)),
                    ),
                ),
            );

        Grid::new()
            .rows([GridLength::STAR])
            .columns([GridLength::STAR])
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .children((scroller,))
    }
}

fn section_title(text: &str) -> View {
    kit::text_block(text)
        .font_size(15.0)
        .font_weight(FontWeight::BOLD)
        .foreground(TEXT_PRIMARY)
        .into()
}

/// 等宽胶囊排布：每行 `per_row` 个，最后一行的空位补 `View::empty()` 占位，
/// 否则最后一行的胶囊会被拉宽。
fn chip_grid(chips: Vec<View>, per_row: usize) -> View {
    // 行内用列下标当 key、末行靠 `View::empty()` 补齐，这套做法只有在"胶囊数
    // 整除 per_row"时才成立。往 Material / Corner 这类枚举里加一项而忘了同步
    // per_row，末行就会列下标复用、整格错位——那种 bug 只在某个具体材质下冒出来，
    // 事后极难定位，所以在入口直接拦。
    assert_eq!(
        chips.len() % per_row,
        0,
        "chip_grid 要求 per_row 整除胶囊数，否则末行占位与列下标 key 都会失效"
    );
    let mut rows: Vec<View> = Vec::new();
    for chunk in chips.chunks(per_row) {
        let mut cells: Vec<View> = chunk.to_vec();
        while cells.len() < per_row {
            cells.push(View::empty());
        }
        rows.push(
            Grid::new()
                .columns(
                    (0..per_row)
                        .map(|_| GridLength::STAR)
                        .collect::<Vec<_>>(),
                )
                .column_spacing(8.0)
                .keyed_children(cells.into_iter().enumerate().map(|(column, cell)| {
                    KeyedView::new(
                        column as u64,
                        Grid::new().grid_column(column as i32).children((cell,)),
                    )
                }))
                .into(),
        );
    }
    StackPanel::new()
        .spacing(8.0)
        .keyed_children(
            rows.into_iter()
                .enumerate()
                .map(|(index, view)| KeyedView::new(index as u64, view)),
        )
        .into()
}

fn chip(label: &str, selected: bool, on_click: impl Fn() + Clone + 'static) -> View {
    Border::new()
        .corner_radius(8.0)
        .background(if selected { SELECTED_BG } else { CHIP_BG })
        .border_brush(if selected {
            crate::prefs::theme::accent()
        } else {
            CHIP_BORDER
        })
        .border_thickness(Thickness::uniform(1.0))
        .padding(10.0)
        .on_pointer_released(move |_info: PointerEventInfo| on_click())
        .content(
            kit::text_block(label.to_string())
                .font_size(13.0)
                .foreground(if selected {
                    crate::prefs::theme::accent()
                } else {
                    TEXT_PRIMARY
                }),
        )
        .into()
}

/// 一行滑块：标签 + 轨道 + 右侧百分比。
///
/// `value` 是**受控属性**（`controlled = "ValueChanged"`）：每一拍都必须声明
/// 当前值，并把控件反馈的新值写回 state，否则拖完会被 reconciler 拨回旧值。
fn slider_row(
    label: &str,
    value: f64,
    on_change: impl Fn(f64) + Clone + 'static,
) -> View {
    Grid::new()
        .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
        .column_spacing(10.0)
        .children((
            kit::text_block(label.to_string())
                .font_size(13.0)
                .foreground(TEXT_PRIMARY)
                .width(96.0)
                .grid_column(0),
            Slider::new()
                .minimum(0.0)
                .maximum(1.0)
                .step_frequency(0.01)
                .value(value)
                .is_thumb_tool_tip_enabled(true)
                .on_value_changed(move |new_value: f64| on_change(new_value))
                .grid_column(1),
            kit::text_block(format!("{:.0}%", value * 100.0))
                .font_size(13.0)
                .foreground(TEXT_SECONDARY)
                .width(44.0)
                .grid_column(2),
        ))
        .into()
}
