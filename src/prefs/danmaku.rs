//! 弹幕样式（持久化）：用户可调的弹幕外观（字号 / 透明度 / 描边 / 阴影）。
//! 存 `%TEMP%\bili-rs\danmaku_style.json`，调节实时应用 + 保存，重开视频自动重设。
//!
//! B站弹幕**没有全局颜色**（每条弹幕颜色由弹幕数据自带，随发送者选择），
//! 因此样式只覆盖"容器级"外观：字号、透明度、描边、阴影样式。

use serde::{Deserialize, Serialize};

use erika::danmaku::{DanmakuLayoutConfig, DanmakuShadowStyle};

/// 用户弹幕样式（bili-rs 层模型，独立于 Erika 便于 JSON 持久化）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DanmakuStyle {
    /// 字号（CSS px，Erika 默认 30）
    pub font_size: f64,
    /// 整体透明度（0.1-1.0，1.0 = 不透明）
    pub opacity: f64,
    /// 描边宽度（0-4，默认 1.0）
    pub outline_width: f64,
    /// 阴影样式：0=无 1=柔和 2=中等 3=强（默认 3=Strong）
    pub shadow: i32,
}

impl Default for DanmakuStyle {
    fn default() -> Self {
        Self {
            font_size: 30.0,
            opacity: 1.0,
            outline_width: 1.0,
            shadow: 3,
        }
    }
}

impl DanmakuStyle {
    /// 转成 Erika 弹幕布局配置：只覆盖用户可调字段，其余用 Erika 默认
    /// （滚动时长/轨道间距/布局开关等不动）。Erika `set_danmaku_config`
    /// 增量应用——相同配置 Unchanged 零开销，字号变化 Layout 重建，
    /// 透明/描边 PaintOnly 刷新。
    pub fn to_erika(&self) -> DanmakuLayoutConfig {
        DanmakuLayoutConfig {
            font_size: self.font_size as f32,
            opacity: self.opacity as f32,
            outline_width: self.outline_width as f32,
            shadow_style: DanmakuShadowStyle::from_code(self.shadow),
            ..DanmakuLayoutConfig::default()
        }
    }
}

fn config_path() -> std::path::PathBuf {
    crate::core::storage::data_dir().join("danmaku_style.json")
}

/// 读取已保存弹幕样式（文件缺失/损坏回退默认值）。
pub fn load() -> DanmakuStyle {
    std::fs::read_to_string(config_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// 保存弹幕样式（调节时调用）。
pub fn save(style: &DanmakuStyle) {
    if let Ok(json) = serde_json::to_string_pretty(style) {
        let path = config_path();
        let _ = std::fs::create_dir_all(path.parent().unwrap());
        if let Err(e) = std::fs::write(&path, json) {
            crate::core::diag::diag(format!("[danmaku_style] 保存失败: {e}"));
        }
    }
}
