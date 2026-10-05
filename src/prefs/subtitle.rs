//! 字幕样式（持久化）：用户可调的字幕外观（字号缩放 / 颜色 / 描边 / 粗体 /
//! 阴影 / 位置）。存应用数据目录（`%LOCALAPPDATA%\bili-rs\subtitle_style.json`），
//! 播放器调节时实时应用 + 保存，打开新视频/分P 时重设（Erika Presenter 自愈
//! 重建可能重置）。

use serde::{Deserialize, Serialize};

use erika::subtitle::{SubtitleStyleConfig, SUBTITLE_OVERRIDE_ALL};
use crate::core::diag::diag;
use crate::core::storage::data_dir;
use erika::subtitle::DEFAULT_SUBTITLE_FONT_SIZE;
use std::fs::create_dir_all;
use std::fs::read_to_string;
use std::fs::write;
use std::path::PathBuf;

/// 用户字幕样式（bili-rs 层模型，独立于 Erika 便于 JSON 持久化）。
/// 对 B站 AI 字幕（VTT 转 ASS 简单文本）用 override 全量强制，字段必生效。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubtitleStyle {
    /// 字号缩放（Erika clamp 0.25-4.0；UI 范围 0.5-2.0，1.0 = 默认）
    pub font_scale: f64,
    /// 文本色 `0xRRGGBBAA`
    pub primary_color_rgba: u32,
    /// 描边/阴影色 `0xRRGGBBAA`
    pub outline_color_rgba: u32,
    /// 描边宽度（ASS 单位，0 = 无描边）
    pub outline_width: f64,
    /// 粗体
    pub bold: bool,
    /// 阴影深度（ASS 单位，0 = 无阴影）
    pub shadow_depth: f64,
    /// ASS 对齐（2 = 底部居中；1-3 底左/中/右，5-7 顶左/中/右）
    pub alignment: i32,
    /// 底部（或顶部，随 alignment）边距
    pub margin_vertical: i32,
}

impl Default for SubtitleStyle {
    fn default() -> Self {
        Self {
            font_scale: 1.0,
            primary_color_rgba: 0xffff_ffff, // 白
            outline_color_rgba: 0x0000_007f, // 半透明黑（Erika 默认描边色）
            outline_width: 2.0,
            bold: false,
            shadow_depth: 0.0,
            alignment: 2, // 底部居中
            margin_vertical: 54,
        }
    }
}

impl SubtitleStyle {
    /// 转成 Erika 样式配置：颜色/描边/粗体/阴影/对齐/边距全量强制覆盖（override
    /// 位全开），字号走独立的全局缩放（font_scale），base size 用 Erika 默认。
    pub fn to_erika(&self) -> SubtitleStyleConfig {
        SubtitleStyleConfig {
            font_family: String::new(),
            font_file_path: String::new(),
            primary_color_rgba: self.primary_color_rgba,
            outline_color_rgba: self.outline_color_rgba,
            font_size: DEFAULT_SUBTITLE_FONT_SIZE,
            outline_width: self.outline_width,
            bold: self.bold,
            italic: false,
            underline: false,
            strike_out: false,
            spacing: 0.0,
            scale_x_percent: 100.0,
            scale_y_percent: 100.0,
            border_style: 1,
            shadow_depth: self.shadow_depth,
            blur: 0.0,
            alignment: self.alignment,
            margin_left: 48,
            margin_right: 48,
            margin_vertical: self.margin_vertical,
            override_mask: SUBTITLE_OVERRIDE_ALL,
        }
    }
}

fn config_path() -> PathBuf {
    data_dir().join("subtitle_style.json")
}

/// 面板 UI 的可调域（与 `player.rs` 的 `style_slider_row` 调用点一一对应）。
///
/// 必须在 `load` 里就夹住：`Slider` 的 `value`/`minimum`/`maximum` 都是**受控
/// 属性**，声明越界值会被原生控件 clamp → "原生值 ≠ 声明值"永远成立 → 每帧
/// 重新下发 → `SetValue → clamp → ValueChanged → observation → 重渲染` 的
/// **高频自激循环**（滑块拖不动 + 面板闪烁 + UI 线程持续繁忙）。
/// 持久化文件里的值可能来自旧版本（当时域更宽）或被手工改过，不能假设它落在
/// 当前 UI 域内。
pub const FONT_SCALE_RANGE: (f64, f64) = (0.5, 2.0);
/// 描边宽度域（面板 0.0~8.0）
pub const OUTLINE_WIDTH_RANGE: (f64, f64) = (0.0, 8.0);
/// 阴影深度域（面板 0.0~8.0）
pub const SHADOW_DEPTH_RANGE: (f64, f64) = (0.0, 8.0);
/// 底部边距域（面板 0~240 整数）
pub const MARGIN_V_RANGE: (i32, i32) = (0, 240);

/// 读取已保存字幕样式（文件缺失/损坏回退默认值）。
///
/// **读出来就夹进 UI 域**（理由见上面各 RANGE 常量）：否则文件里的越界值会让
/// 样式面板的 Slider 陷入"声明 → 被 clamp → 再声明"的高频循环。
pub fn load() -> SubtitleStyle {
    let mut style: SubtitleStyle = read_to_string(config_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    style.clamp_to_ui_range();
    style
}

impl SubtitleStyle {
    /// 把可调字段夹进 UI 域（`load` 与 `save` 都调用：读写两侧都不会再传播
    /// 越界值）。
    pub fn clamp_to_ui_range(&mut self) {
        self.font_scale = self
            .font_scale
            .clamp(FONT_SCALE_RANGE.0, FONT_SCALE_RANGE.1);
        self.outline_width = self
            .outline_width
            .clamp(OUTLINE_WIDTH_RANGE.0, OUTLINE_WIDTH_RANGE.1);
        self.shadow_depth = self
            .shadow_depth
            .clamp(SHADOW_DEPTH_RANGE.0, SHADOW_DEPTH_RANGE.1);
        self.margin_vertical = self
            .margin_vertical
            .clamp(MARGIN_V_RANGE.0, MARGIN_V_RANGE.1);
    }
}

/// 保存字幕样式（调节时调用）。
pub fn save(style: &SubtitleStyle) {
    // 落盘前也夹一次：`update` 的标量调节路径理论上已经在域内，但样式还可能
    // 从别处（未来的导入/同步）进来，两侧都夹最省心。
    let mut style = style.clone();
    style.clamp_to_ui_range();
    if let Ok(json) = serde_json::to_string_pretty(&style) {
        let path = config_path();
        let _ = create_dir_all(path.parent().unwrap());
        if let Err(e) = write(&path, json) {
            diag(format!("[subtitle_style] 保存失败: {e}"));
        }
    }
}
