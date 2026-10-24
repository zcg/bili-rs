//! 「外观」设置窗口：背景材质 / 材质浓度 / 背景透明度 / 窗口圆角。
//!
//! 做成独立窗口而不是设置页里的一个区块：这里有两个滑块，塞进已经很长的
//! 设置页只能挤成一条，也放不下拖动时需要的实时预览。
//!
//! 所有改动**立即** `appearance::set(..)`——没有"应用"按钮。`set` 会广播给
//! 包括本窗口在内的每一个窗口，所以拖滑块时主窗口、播放器窗口的材质是跟手的。

use windows_reactor::*;

use crate::prefs::appearance::{self, Appearance, Corner, Material, Motion};
use crate::ui::kit;

// 文字色走 `crate::ui::kit` 的调色板真源（跟随系统明暗的函数）。
// 本文件此前自带一份拷贝，浅色主题下就是白底白字——不要再复制回来。
#[derive(Clone)]
pub enum AppearanceMsg {
    SetMaterial(Material),
    SetIntensity(f64),
    SetOpacity(f64),
    SetCorner(Corner),
    /// 动画档位（关闭 / 快速 / 标准 / 舒缓）。改的是全站过渡时长，见
    /// `crate::ui::kit::motion` 与 `prefs::appearance::Motion`。
    SetMotion(Motion),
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
        // 存活判据必须是 `is_alive()`，**不能**是 `send()` 的返回值：`send` 返回
        // `false` 还有第三个原因——"队列瞬时占满"（容量 4096，见 windows-reactor
        // `core/component/mod.rs` 的 `LocalSender`）。那时本窗口明明还开着，据
        // 此把订阅判死会让它**此后再也不响应外观变更**（改主题它一直是旧的，
        // 非重开不可）。`is_alive()` 决定"要不要回收订阅"，`send` 的结果只
        // 表示"这一条消息被丢了"。详见 `prefs::appearance::subscribe_checked`。
        // ⚠️ 迁移：新版 `LocalSender` 没有 `is_alive()`，按发送结果判定存活
        // （队列瞬时占满会被误判成"窗口已关"，旧实现靠 `is_alive` 区分这一点）。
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
            AppearanceMsg::SetMotion(motion) => Appearance { motion, ..current },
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
        //
        // 选中态完全由 `current.material` 决定，且每拍重新声明一次——胶囊本体
        // 是无状态的 `Button`（见 `kit::chip`），没有"控件自己记住的选中态"
        // 可以跟 state 脱节。这里刻意不留任何渲染期缓存：`current` 就是这一拍的
        // 真值，点一下 → SetMaterial → `appearance::set` 广播 → 本窗口收到
        // `Changed` 重绘 → 高亮跟着 state 走。
        sections.push(("materials-title", section_title("背景材质")));
        // ★ F2：这台机器渲染不了当前材质时**明说**。
        //
        // 此前这条路径完全静默：不支持 → 页面退回不透明 → 五种材质看起来一模一样，
        // 用户既不知道原因、也没法判断"是我设置错了还是这台机器不支持"。
        // 一句提示就能把"设置没生效"和"系统不支持"这两件事彻底分开。
        if !current.material_is_live() && current.material != Material::None {
            sections.push((
                "material-unsupported",
                kit::text_block(format!(
                    "当前系统无法渲染「{}」，已退回不透明底色。\
                     常见于远程桌面、部分虚拟机与较老的显卡驱动；\
                     材质本身没有选错，可以照常切换，但在这台机器上不会有区别。",
                    current.material.label()
                ))
                .font_size(12.0)
                .foreground(kit::text_secondary())
                .into(),
            ));
        }
        let chips: Vec<View> = Material::ALL
            .iter()
            .map(|material| {
                let material = *material;
                let sender = sender.clone();
                kit::chip(material.label(), material == current.material, move || {
                    let _ = sender.send(AppearanceMsg::SetMaterial(material));
                })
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
                kit::chip(corner.label(), corner == current.corner, move || {
                    let _ = sender.send(AppearanceMsg::SetCorner(corner));
                })
            })
            .collect();
        sections.push(("corners", chip_grid(corners, 3)));

        // ---- 动画档位 ----
        //
        // 四档是**全站过渡时长的开关**（列表卡片悬停反馈、登录弹窗入场都读它，
        // 见 `crate::ui::kit::motion`）。放在「外观」：它管的是"整个应用的动效
        // 快慢"，与材质 / 圆角同样全站生效。
        //
        // 设置页的「外观与个性化」里另有同一档位的入口（`ui/page/settings.rs`），
        // 读写的都是 `prefs::appearance` 这一个真源——两处点哪边都行，不会打架。
        // 之所以在设置页也放一份：动态画面敏感的用户找的是"设置里能关动画的开关"，
        // 不该要求他们先猜到它藏在二级「外观」窗口里。
        //
        // 「关闭」不是"时长为 0"：各调用点拿到 `None` 就**不挂过渡属性**、直接渲染
        // 终值（0ms 的 WinUI 过渡会在 native 侧炸掉），所以关闭档下不会有任何
        // 半透明的中间帧。
        sections.push(("motion-title", section_title("动画")));
        let motions: Vec<View> = Motion::ALL
            .iter()
            .map(|motion| {
                let motion = *motion;
                let sender = sender.clone();
                kit::chip(motion.label(), motion == current.motion, move || {
                    let _ = sender.send(AppearanceMsg::SetMotion(motion));
                })
            })
            .collect();
        // 4 档正好排满一行（`chip_grid` 的 per_row 必须整除胶囊数，见该函数断言）。
        sections.push(("motions", chip_grid(motions, 4)));
        sections.push((
            "motion-note",
            kit::caption(
                "动画档位控制全站的过渡时长（列表卡片的悬停反馈、登录弹窗的入场）。\
                 选「关闭」则所有过渡直接跳到位——晕动症 / 前庭敏感的用户建议关闭。\
                 设置页的「外观与个性化」里也有同一开关。\
                 缓动曲线由 WinUI 的隐式过渡内置决定，当前不可调。",
            )
            .foreground(kit::text_secondary())
            .text_wrapping(TextWrapping::Wrap)
            .into(),
        ));

        sections.push((
            "note",
            kit::caption(
                "材质的浓度与透明度由系统的合成控制器实时调节，改动立即生效并同步到所有已打开的窗口。\
                 云母 / 亚克力的通透效果需要系统开启「透明效果」；窗口圆角只有 4px 与 8px 两档，\
                 系统不提供更大的窗口圆角。",
            )
            .foreground(kit::text_secondary())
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
            .children((scroller,)).into()
    }
}

fn section_title(text: &str) -> View {
    kit::text_block(text)
        .font_size(15.0)
        .font_weight(FontWeight::BOLD)
        .foreground(kit::text_primary())
        .into()
}

/// 等宽胶囊排布：每行 `per_row` 个，最后一行的空位补 `StackPanel::new().into()` 占位，
/// 否则最后一行的胶囊会被拉宽。
fn chip_grid(chips: Vec<View>, per_row: usize) -> View {
    // 曾经这里有一条 `assert_eq!(chips.len() % per_row, 0)`，理由是"末行列下标
    // key 复用会整格错位"。**那条理由不成立**，本轮移除：
    //
    // 1. key 是**每个 Grid 内部**的列下标（`keyed_children` 挂在每行自己的
    //    `Grid` 上），不是全局下标。所以第 1 行的 key {0,1,2} 与第 2 行的
    //    {0,1,2} 处在**不同的父节点**下，不存在复用。
    // 2. 末行的空位是**无条件**补的（下一段 `while cells.len() < per_row`），
    //    所以末行照样占满 `per_row` 个 STAR 列，胶囊宽度与整行一致。
    //
    // 也就是说非整除是**正确**的：`Material::ALL` 少一档后（AcrylicThin 下线）
    // 5 个胶囊 / 3 列的末行就是 2 真 + 1 空，那正是想要的样子。留着断言只会让
    // "枚举减一项"变成一次运行时 panic —— 这类把布局约束写成运行期断言的守卫，
    // 代价大于收益。回归由 `chip_grid_last_row_is_padded` 覆盖。
    assert!(
        per_row > 0,
        "chip_grid 的 per_row 必须为正，否则 chunks(..) 会 panic"
    );
    let mut rows: Vec<View> = Vec::new();
    for chunk in chips.chunks(per_row) {
        let mut cells: Vec<View> = chunk.to_vec();
        while cells.len() < per_row {
            cells.push(StackPanel::new().into());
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
                .foreground(kit::text_primary())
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
                .foreground(kit::text_secondary())
                .width(44.0)
                .grid_column(2),
        ))
        .into()
}
