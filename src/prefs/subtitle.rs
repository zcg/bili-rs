//! 字幕样式（持久化）：用户可调的字幕外观（字号缩放 / 颜色 / 描边 / 粗体 /
//! 阴影 / 位置）。存应用数据目录（`%LOCALAPPDATA%\bili-rs\subtitle_style.json`），
//! 播放器调节时实时应用 + 保存，打开新视频/分P 时重设（Erika Presenter 自愈
//! 重建可能重置）。

use serde::{Deserialize, Serialize};

use erika::subtitle::{SubtitleStyleConfig, SUBTITLE_OVERRIDE_ALL};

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
            font_size: erika::subtitle::DEFAULT_SUBTITLE_FONT_SIZE,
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

fn config_path() -> std::path::PathBuf {
    crate::core::storage::data_dir().join("subtitle_style.json")
}

/// 读取已保存字幕样式（文件缺失/损坏回退默认值）。
pub fn load() -> SubtitleStyle {
    std::fs::read_to_string(config_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// 保存字幕样式（调节时调用）。
pub fn save(style: &SubtitleStyle) {
    if let Ok(json) = serde_json::to_string_pretty(style) {
        let path = config_path();
        let _ = std::fs::create_dir_all(path.parent().unwrap());
        if let Err(e) = std::fs::write(&path, json) {
            crate::core::diag::diag(format!("[subtitle_style] 保存失败: {e}"));
        }
    }
}
