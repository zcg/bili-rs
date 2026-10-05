//! 「自定义主题色」选色盘窗口：WinUI `ColorPicker`，拖动即时生效。
//!
//! 做成独立窗口而不是设置页里的一个区块：色板 + 滑杆需要拖动时的实时预览，塞进
//! 已经很长的设置页只能挤成一条（同 [`crate::ui::appearance_window`]）。
//!
//! **为什么这个组件在 `ui/` 而不在 `prefs/`**：它是一个 UI 组件（`impl Component`），
//! 而 `prefs` 是数据层——强调色的读/写/持久化留在 [`crate::prefs::theme`]，组件本身
//! 归 UI 层。同类的 [`crate::ui::appearance_window::AppearanceWindow`] 一直就放在
//! `ui/`，两者归置此前不一致；层规则被破一次就会被破第二次，所以整体搬过来。
//!
//! 开窗路径：触发点是设置页里的深层按钮回调（没有 `ComponentContext`），而新版
//! reactor 删掉了 `ReactorWindow` / `WindowHandle`——开窗只能由持有
//! `ComponentContext` 的组件调 `open_window`。因此 [`open_color_picker_window`] 只把
//! 请求投入 [`crate::core::window_bus`]，由根组件（`app.rs`）的周期 tick 在 `update`
//! 里 drain 并真正开窗。

use windows_reactor::{
    ChildrenControl, Color, ColorPicker, Component, ComponentContext, FontWeight,
    HorizontalAlignment, LayoutControl, StackPanel, Thickness, View, ViewContext, WindowVisuals,
};

use crate::prefs::theme::set_accent;
use crate::core::window_bus::WindowRequest;
use crate::core::window_bus::request;
use crate::prefs::appearance::get;
use crate::prefs::appearance::subscribe_checked;

/// 选色盘窗口（独立小窗；拖动即时生效——`on_color_changed` 直接写强调色）。
pub struct ColorPickerWindow {
    argb: u32,
}

pub enum ColorPickerMsg {
    /// 外观已变更：重绘一次，`view()` 自己重新读外观。
    AppearanceChanged,
    /// 拖动/输入导致的颜色变化
    Changed(Color),
}

impl Component for ColorPickerWindow {
    type Input = u32;
    type Message = ColorPickerMsg;

    fn create(input: &u32, cx: &ComponentContext<Self>) -> Self {
        let appearance_tx = cx.sender();
        // 存活判据必须是 `is_alive()`，**不能**是 `send()` 的返回值：`send` 返回
        // `false` 还有第三个原因——"队列瞬时占满"（容量 4096，见 windows-reactor
        // `core/component/mod.rs` 的 `LocalSender`）。那时本窗口明明还开着，据
        // 此把订阅判死会让它**此后再也不响应外观变更**。`is_alive()` 决定"要
        // 不要回收订阅"，`send` 的结果只表示"这一条消息被丢了"。详见
        // `prefs::appearance::subscribe_checked`。
        subscribe_checked(move || {
            if !appearance_tx.is_alive() {
                return false;
            }
            let _ = appearance_tx.send(ColorPickerMsg::AppearanceChanged);
            true
        });
        Self { argb: *input }
    }

    fn update(&mut self, m: ColorPickerMsg, _cx: &ComponentContext<Self>) {
        match m {
            ColorPickerMsg::AppearanceChanged => {}
            ColorPickerMsg::Changed(c) => {
                // 受控属性必须回写：`ColorPicker::Color` 的 feedback 是
                // `ColorChanged`（`feedback_contract = "synchronous_exact"`），
                // 框架会把用户刚选的颜色写回控件属性并标脏本组件；下一帧
                // reconciler 再拿 `view()` 里声明的 `initial` 与它比对——声明值
                // 若还停在旧色，用户刚选的颜色就会被拨回去。所以这里必须同步
                // 组件自己保存的 ARGB，`view()` 才有正确的声明值。
                self.argb =
                    ((c.a as u32) << 24) | ((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32;
                set_accent(self.argb);
            }
        }
    }

    fn view(&self, _input: &u32, cx: &mut ViewContext<Self>) -> View {
        use crate::ui::kit;
        cx.window_title("自定义主题色");
        cx.window_visuals(
            get().apply(WindowVisuals::new().client_size(440.0, 560.0)),
        );
        // 文字色走真源：写死近白在浅色主题下就是浅字压浅底（这个窗口是独立弹窗，
        // 不受页面那批改动影响，属于"浅色主题不可读"漏网的一处）。
        let text_primary = kit::text_primary();
        let initial = Color::argb(
            ((self.argb >> 24) & 0xFF) as u8,
            ((self.argb >> 16) & 0xFF) as u8,
            ((self.argb >> 8) & 0xFF) as u8,
            (self.argb & 0xFF) as u8,
        );
        StackPanel::new()
            .spacing(12.0)
            .margin(Thickness::uniform(16.0))
            .children((
                kit::text_block("选择主题色")
                    .font_size(16.0)
                    .font_weight(FontWeight::BOLD)
                    .foreground(text_primary),
                ColorPicker::new()
                    .color(initial)
                    .is_hex_input_visible(true)
                    .is_color_slider_visible(true)
                    .on_color_changed(cx.callback(ColorPickerMsg::Changed))
                    .horizontal_alignment(HorizontalAlignment::Stretch),
            ))
    }
}

/// 请求打开选色盘窗口（可从任意回调调用）。
pub fn open_color_picker_window(initial_argb: u32) {
    request(WindowRequest::ColorPicker {
        argb: initial_argb,
    });
}
