//! 独立播放窗口（独立组件窗口）
//!
//! 主窗口/搜索/UP 空间点卡片 → `open_player_window` 经 `window_bus` 入队，
//! 由 app.rs 根组件的 tick 在 `update` 里 drain 后
//! `cx.open_window(View::component::<PlayerWindow>(bvid))` 真正开窗。
//! 播放器渲染（Erika present）与控制 UI 全在该组件窗口内。
//!
//! 迁移要点（旧 → 新 windows-reactor）：
//! - 旧自由函数 `player_window(cx, bvid) -> Element` → `pub struct PlayerWindow`
//!   + `impl Component`；原 hooks 状态全部搬进 struct 字段。
//! - 事件回调不再直接改状态，只 `cx.message(..)` / `cx.callback(..)` 排队，
//!   由 `update` 统一改状态（改完自动重新 `view`）。
//! - `DispatcherTimer` → `ComponentContext::set_timeout` 自唤醒链 / 一次性延时；
//!   `Option<ComponentTimer>` 字段持有，重设前先 `cancel()`。
//! - `on_rendering` → `ElementRef<SwapChainPanel>::observe_surface` 的
//!   `SwapChainPanelEvent::Rendering`；每帧渲染仍由 UI 线程驱动。
//! - `KeyboardAccelerator`/`VirtualKey` → `KeyAccelerator`/`AcceleratorKey`；
//!   新库只暴露少数虚拟键（见快捷键段落注释中的能力缺口说明）。

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_reactor::*;

use crate::core::sprite::{SpriteFrameCache, SpritePlan, slice_sprite_frames};
use crate::model::{
    CollectionVideoModel, CommentEmote, CommentItem, CommentPicture, FavFolderModel,
    SubtitleTrackModel, VideoDetailModel, fmt_count, fmt_duration, fmt_duration_ms,
};
use crate::playback::{NetworkDiag, Player, policy};
use crate::api;
use better_mimalloc_rs::ProcessInfo;
use bpi_rs::sponsorblock::SegmentItem;
use crate::api::auth::is_logged_in;
use crate::api::auth::nav;
use crate::api::cdn;
use crate::api::cdn::Mode;
use crate::api::cdn::current_name;
use crate::api::cdn::mode;
use crate::api::cdn::switch_mode;
use crate::api::comment::add;
use crate::api::comment::check_comment;
use crate::api::fav::FavProbe;
use crate::api::fav::add_toview;
use crate::api::fav::fav_folders;
use crate::api::fav::folders_containing_aid;
use crate::api::video;
use crate::api::video::DanmakuMergeStats;
use crate::api::video::coin_video;
use crate::api::video::fallback_mirror_url;
use crate::api::video::favorite_video;
use crate::api::video::follow_up;
use crate::api::video::host_error_score;
use crate::api::video::is_pcdn_url;
use crate::api::video::like_video;
use crate::api::video::play_stream_for_qn_with_cdn;
use crate::api::video::report_watch_progress;
use crate::api::video::send_danmaku;
use crate::api::video::unfavorite_video;
use crate::api::video::{RelationState, up_relation};
use crate::api::video::video_relation;
use crate::core::danmaku_merge::Danmaku;
use crate::core::datetime;
use crate::core::diag::Source;
use crate::core::diag::diag;
use crate::core::diag::diag_file;
use crate::core::diag::event;
use crate::core::diag::take_ticks;
use crate::core::diag::wall_now;
use crate::core::image_cache::display_uri;
use crate::core::shell::BilibiliTarget;
use crate::core::shell::extract_url;
use crate::core::shell::image_stem;
use crate::core::shell::open_url;
use crate::core::shell::parse_bilibili;
use crate::core::shell::save_image;
use crate::core::sprite::downsample_page;
use crate::core::sprite::sprite_page_url;
use crate::core::storage::data_dir;
use crate::core::window_bus::WindowRequest;
use crate::core::window_bus::request;
use crate::playback::PREPARE_WORST_CASE_MS;
use crate::playback::StreamDiag;
use crate::playback::candidates_without_probe;
use crate::playback::diag_trusted;
use crate::playback::live_player_instances;
use crate::playback::peek_candidates;
use crate::playback::prepare_candidates;
use crate::playback::url_ttl::earliest_deadline_ms;
use crate::playback::video_read_ahead_bytes;
use crate::prefs::appearance::get;
use crate::prefs::appearance::subscribe_checked;
use crate::prefs::danmaku;
use crate::prefs::danmaku::DanmakuStyle;
use crate::prefs::danmaku::block_words_rev;
use crate::prefs::danmaku::load_merge;
use crate::prefs::danmaku::merge_rev;
use crate::prefs::danmaku::save_with_ui_appearance;
use crate::prefs::font;
use crate::prefs::font::effective;
use crate::prefs::net_adaptive::diag_rows;
use crate::prefs::net_adaptive::host_matches;
use crate::prefs::net_adaptive::kick_seed_probe;
use crate::prefs::net_adaptive::supply_line;
use crate::prefs::net_adaptive::supply_snapshot;
use crate::prefs::playback;
use crate::prefs::playback::resolve_request_qn;
use crate::prefs::sponsorblock::SegmentAction;
use crate::prefs::sponsorblock::action_of;
use crate::prefs::sponsorblock::category_label;
use crate::prefs::sponsorblock::enabled;
use crate::prefs::sponsorblock::fetch_segments;
use crate::prefs::sponsorblock::report_viewed;
use crate::prefs::sponsorblock::with_settings;
use crate::prefs::subtitle;
use crate::prefs::subtitle::SubtitleStyle;
use crate::prefs::subtitle::save;
use crate::ui::kit::caption;
use crate::ui::kit::text_block;
use crate::window::up::open_up_window;
use erika::core::PlayerState;
use erika::danmaku::DanmakuPreparedStats;
use erika::danmaku::DanmakuTimeline;
use erika::presenter::PresenterStats;
use erika::source::request_host_switch;
use erika::source::source_diag_snapshot_slot;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use std::cmp::Reverse;
use std::env::temp_dir;
use std::fs::create_dir_all;
use std::fs::read_to_string;
use std::fs::remove_file;
use std::fs::rename;
use std::fs::write;
use std::iter::once;
use std::iter::repeat_n;
use std::mem::size_of;
use std::path::PathBuf;
use std::process::Command;
use std::ptr::null_mut;
use std::result::Result;
use std::sync::Condvar;
use std::sync::OnceLock;
use std::thread::Builder;
use std::thread::sleep;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

/// 双泛型 `Result` 别名：`use windows_reactor::*` 会把 `Result` 遮蔽为单泛型
/// 别名（`windows_core::Result`），本文件凡是「值 + 错误串」的地方都用它。
type Res<T> = Result<T, String>;

use crate::ui::card::CardHover;
use crate::ui::kit;

// 品牌色 / 文字 / 卡片色走 `crate::ui::kit` 的调色板真源（跟随系统明暗的函数）。
// 本文件此前自带一份拷贝，浅色主题下就是白底白字——不要再复制回来。

/// 简介区固定高度（DIP，**默认字号下**）：长简介内部滚动，不撑爆左列 Auto 行 →
/// 播放器 Star 行稳定不被挤压。13px 字约 5 行可见，更多内容滚轮查看。
///
/// **96 → 130**：UP 信息与操作按钮合并成一行（见 `INFO_AREA_H_AT_1X` 的注释）
/// 省下的高度让给简介 —— 用户要的"节省空间、给简介腾出更多地方"就是这一句。
///
/// ⚠️ **运行时要用 [`desc_area_height`]**，不要直接用这个常量：里面是文字，字号一调
/// 需要的行数就变，而这个高度是**定值**（定值才能保证播放器 Star 行不被挤压）。
/// 直接用常量 → 用户调大字号后简介底部被静默裁掉。
const DESC_AREA_HEIGHT_AT_1X: f64 = 130.0;

/// 简介区固定高度（DP，按当前字号缩放）。
///
/// 随字号等比放大：字号大了，同样高度里能看到的行数不变、行本身变高 → 内容总高
/// 会溢出被裁。等比放大正好让"可见行数"保持不变，也就是用户改字号时**可见信息量
/// 不变、字变大**，符合直觉。
fn desc_area_height() -> f64 {
    effective(DESC_AREA_HEIGHT_AT_1X)
}

/// 信息区（UP 主行 + 操作按钮 + 简介）所在左列行的固定高度（DIP，**默认字号下**）。
/// 左列行由 Auto 改 Pixel 固定：收藏/分享面板已改用原生 `Flyout`（挂在各自按钮上、
/// 作为溢出层显示在上方视频区，不参与布局）→ 打开面板时播放器 Star 行不会被挤压。
///
/// **240 → 220**：UP 信息与操作按钮合并成一行，省掉了独立的按钮行
/// （行高约 34 DIP − 行间距 12 = 净省 22）。视频区是 `Star` 行，所以这个改动
/// **不影响**播放画面尺寸，只影响简介能显示多少字。
///
/// 逐项预算（`info_section` 的 `action_bar` 是 `[Auto, Auto]` 两行，两行都按内容
/// 取高，**加起来必须 ≤ 本常量**，否则底部被裁 —— 这条约束以前没人写下来，
/// 于是"简介叠到 UP 行上"和"简介被裁一半"两种故障都能悄悄发生）：
/// ```text
///   第 0 行  UP 信息（三行文字 19+16+15，行内间距 2×2）  ≈ 54
///   行间距                                                12
///   第 1 行  简介 Border 12×2 padding + ScrollViewer      = 24 + 130 = 154
///                                                      合计 ≈ 220
/// ```
/// 两行里只有**文字**部分随字号长，行间距 12 和 padding 24 是纯间距、**不**长。
/// ⚠️ 所以**不能**把 220 整体乘系数当预算 —— 缩小侧会不够：
/// `scale=0.75` 时逐项需求 = 54×0.75 + 12 + 24 + 130×0.75 = **169.5**，
/// 而整体缩放只给 165 → **简介底部被裁掉 4.5 DIP**（实测，`info_area_fits_both_rows`
/// 会红）。放大侧恰好相反：整体缩放给的更多（1.6 时 352 vs 需求 330）。
///
/// 正确做法是**按同一口径逐项算**，见 [`info_area_h()`]。
///
/// ⚠️ **运行时要用 [`info_area_h`]**，理由同 [`DESC_AREA_HEIGHT_AT_1X`]。
const INFO_AREA_H_AT_1X: f64 = 220.0;

/// UP 信息行（第 0 行）的高度（DP，**默认字号下**）：三行文字 19+16+15 + 行内间距 2×2。
///
/// 独立成常量而不是塞进 `info_area_h()` 里写死，因为它和 `DESC_AREA_HEIGHT_AT_1X`
/// 是同一类东西（"含文字所以随字号长"），两边口径必须一致才守得住预算。
const UP_ROW_H_AT_1X: f64 = 54.0;

/// `action_bar` 的行间距（DP）：**纯间距，不随字号变**。
const INFO_ROW_SPACING: f64 = 12.0;

/// 简介 Border 的内边距（DP，上下各 12）：**纯间距，不随字号变**。
const DESC_PADDING: f64 = 12.0 * 2.0;

/// 信息区固定高度（DP，按当前字号缩放）。
///
/// **逐项算**而不是整体乘 —— 详见 [`INFO_AREA_H_AT_1X`] 那一段：只有含文字的两项
/// （UP 行、简介区）乘系数，纯间距两项（行间距、简介内边距）保持原值。
///
/// 两处独立推导必须相等：`desc_area_height()`（给 ScrollViewer 的）与这里（给 Grid
/// 行的预算），相等性由 `info_area_fits_both_rows` 守住。
fn info_area_h() -> f64 {
    let scale = font::scale();
    // 含文字的两项：等比放大 → 可见行数不变、字变大（改字号时可见信息量不变）
    let text_part = UP_ROW_H_AT_1X * scale + desc_area_height();
    // 纯间距的两项：不动
    text_part + INFO_ROW_SPACING + DESC_PADDING
}

/// 避让**两行**控制条所需的底部间距（约）：第一行进度条 34 + 行距 6 +
/// 第二行按钮 32 + 容器上下内边距 ≈ 92px，留一点余量取 100。
///
/// 悬浮在控制条**上方**的浮层（过渡提示、发弹幕输入框）用它做 bottom margin。
/// 这两处原先分别是 56 / 68 —— 那是控制条还是**单行**时代的常量；控制条改成
/// 两行后高度涨了约 38px，不改就会被控制条压住。
const CONTROL_BAR_CLEARANCE: f64 = 100.0;

/// 控制条自身的水平内边距（DIP），与 `control_bar` 里 `.padding(uniform(10.0))`
/// 同值。**必须跟着那个 padding 一起改**。
///
/// 用途只有一处：拖动气泡的水平定位。气泡现在是**独立层**（坐标原点 = 视频区左
/// 边缘，见 `control_bar` 文档），而 `tip_left` 是相对**进度条**起点算的；进度条
/// 被控制条内缩了这 10 DIP，不补回来气泡会整体左偏 —— 在最左端悬停时正好被视频
/// 区左缘切掉一小块。
const CONTROL_BAR_H_PADDING: f64 = 10.0;

/// 字幕「CC」按钮的宽度 / 高度（DIP）。
///
/// **有轨时比其他控制按钮（40×32）小一圈**：用户 2026-09 的原话——人工字幕与
/// AI 字幕互为补充、谁有都行，按钮"可以变小一点"，并明确说不要用汉字展示
///（见 [`PlayerWindow::subtitle_button`] 的图标说明）。缩小到 32×28 后它仍
/// 是控制条里唯一带弹出菜单的图标按钮（菜单项是汉字，按钮本身不是）。
/// 三个版本沿革：96 宽的下拉框（用户否掉）→ 40×32 图标钮（与同排同栅格）
/// → 32×28（无轨消失 + 有轨小一号，见 `subtitle_button_visible`）。
const SUBTITLE_BTN_W: f64 = 32.0;
/// 见 [`SUBTITLE_BTN_W`]。
const SUBTITLE_BTN_H: f64 = 28.0;

/// 字幕菜单首项（"关闭字幕"）的固定文案。
///
/// **照抄上游**：PiliPlus `plugin/pl_player/view/view.dart:708`、PiliNara
/// 同文件 `:836` 的菜单首项都是这四个字。用户否掉的是**按钮文案**写
/// "关闭字幕"（那是下拉框的表头），不是菜单里的这个动作项。
const SUBTITLE_OFF_LABEL: &str = "关闭字幕";

/// 字幕（CC）菜单的一项。
#[derive(Debug, Clone, PartialEq, Eq)]
struct SubtitleMenuItem {
    /// 菜单上显示的文字。**也是回调唯一能拿到的载荷**：reactor 的 `Menu` 只在
    /// `MenuFlyoutItem::Click` 里派发 label（`element.rs` 的
    /// `pub on_click: Callback<String>`），`key` 不参与派发。
    label: String,
    /// 当前是否生效（第 0 项 = "关闭字幕"；`1..=` = 轨道第 `idx-1` 项）。
    checked: bool,
}

/// 字幕（CC）菜单的条目表（纯函数，可单测）。
///
/// 顺序与上游一致：第 0 项固定"关闭字幕"，其后按轨道原序排列；标签取
/// `lan_doc`（PiliPlus `plugin/pl_player/view/view.dart:721` 的
/// `e.lanDoc ?? e.lan`——我们的 `SubtitleTrackModel.lan_doc` 由
/// `api::video::to_track` 填好，AI 轨道已带"（AI）"后缀，见
/// `subtitle.dart:15-21` 的同款处理，所以空值兜底只是防御）。
///
/// **人工字幕与 AI 字幕在这张表里是同一条流水线**：AI 不是另一种菜单、也不是
/// 另一个开关，只是 `lan_doc` 上带后缀的一条普通轨道——这正是用户要的"两种
/// 都可以在一起用，只是用户选择罢了"。
///
/// **label 唯一化是必需的**：回调只能拿到 label（同上），两条轨道若 `lan_doc`
/// 相同，`position` 会把第 2 条的点击解析成第 1 条。消歧后缀用**语言码 `lan`**
///（`zh-CN` / `ai-zh`，本身有信息量），而不是纯序号——用户明确反对菜单里出现
/// 无关的数字尾巴。
fn subtitle_menu_labels(tracks: &[SubtitleTrackModel], current: usize) -> Vec<SubtitleMenuItem> {
    let base: Vec<String> = tracks
        .iter()
        .map(|t| {
            let doc = t.lan_doc.trim();
            if doc.is_empty() {
                t.lan.clone()
            } else {
                doc.to_string()
            }
        })
        .collect();
    let mut items = Vec::with_capacity(base.len() + 1);
    items.push(SubtitleMenuItem {
        label: SUBTITLE_OFF_LABEL.to_string(),
        checked: current == 0,
    });
    for (i, label) in base.iter().enumerate() {
        let label = if base[..i].contains(label) {
            format!("{label} · {}", tracks[i].lan)
        } else {
            label.clone()
        };
        items.push(SubtitleMenuItem {
            label,
            checked: current == i + 1,
        });
    }
    items
}

/// CC 按钮的三态判据（纯函数，可单测）：`(可用, 已开启, 提示文案)`。
///
/// - **可用**：至少有一条字幕轨道。`current` 越界不影响可用性——轨道表刚到、
///   选中索引还没跟上时不该把按钮灰掉。
/// - **已开启**：当前选中了**存在的**轨道（`current` 落在 `1..=len`）。PiliPlus
///   用 `val == 0` 判"关闭"（`view.dart:733`），我们多做一次上界检查：索引越界
///   时按钮不该显示成"字幕开着"。
/// - **提示**：可用时是动作名，不可用时说明原因（"点了没反应"的反面——虽然
///   WinUI 的 `ToolTipService` 对被禁用的控件不一定弹，见 `subtitle_button`）。
fn subtitle_button_state(track_count: usize, current: usize) -> (bool, bool, &'static str) {
    let enabled = track_count > 0;
    let active = enabled && current >= 1 && current <= track_count;
    let tip = if enabled { "字幕" } else { "当前视频无字幕" };
    (enabled, active, tip)
}

/// CC 按钮的显隐判据（纯函数，可单测）：**任一轨（含 AI）→ 显示；完全无轨 →
/// 不显示**。
///
/// 用户原话（2026-09 补充需求）："如果字幕这边为空白——没有字幕，连 AI 字幕
/// 也没有，什么字幕都没有——那么就不显示字幕按钮那个控件"。旧行为是"无轨
/// 保留禁用态灰 CC、位置不塌陷"，用户明确要求改成**直接不显示**——有轨才显示。
fn subtitle_button_visible(track_count: usize) -> bool {
    track_count > 0
}

/// 进度条画面预览：时间（秒）→ 目标帧坐标 `(frame, page, x, y)`。
///
/// 纯函数（可单测）：无计划 / 时间越界 / 帧越界 → `None`，调用方降级为
/// 纯时间气泡。组合语义固定为 `frame_index_at`（秒→帧）→ `page_xy`（帧→
/// 页内坐标），防止两处接线各自实现一遍、语义漂移。
fn sprite_target(plan: Option<&SpritePlan>, secs: f64) -> Option<(usize, usize, usize, usize)> {
    let plan = plan?;
    let frame = plan.frame_index_at(secs)?;
    let (page, x, y) = plan.page_xy(frame)?;
    Some((frame, page, x, y))
}

/// 进度条指针悬停换算：局部 x（DIP）→ 秒（纯函数，可单测）。
///
/// "鼠标放哪指哪"：`secs = x / slider_w * duration`，越界夹到 [0, duration]；
/// 进度条宽度未知（首帧）或时长为 0 时返回 `None`（调用方回退当前播放位置）。
fn hover_secs_at(x: f64, slider_w: f64, duration: f64) -> Option<f64> {
    if slider_w <= 0.0 || duration <= 0.0 {
        return None;
    }
    Some((x / slider_w).clamp(0.0, 1.0) * duration)
}

/// 自绘气泡的上移量（DIP，纯函数，可单测）：带预览图 = 图片高 + 文字/内边距
/// 余量；无图 = 旧的固定 40.0（纯时间文字小气泡）。
fn drag_tip_up(img_h: Option<f64>) -> f64 {
    img_h.map_or(40.0, |h| h + 34.0)
}

/// 雪碧图页字节缓存上限（页）。
///
/// 每页 = 一张 1600×900 JPEG（数百 KB），3 页 ≈ 1~2MB。一次拖动通常只落在
/// 连续一两页内，3 页足够覆盖"来回扫"的常见形态；再多对内存预算（400~
/// 500MB）不划算——页字节没进 LRU 128 帧的统计口径，是独立的常驻小块。
/// 超过上限丢最旧页（FIFO）。
const SPRITE_PAGE_CACHE_CAP: usize = 3;

/// 字幕「CC」按钮 / 菜单的单测。
///
/// 最该被锁住的一条：**人工字幕与 AI 字幕必须同时出现在同一张菜单里** ——
/// 用户原话"因为这个字幕有的是用户自己上传的人工字幕，还有一些是 AI 字幕，
/// 这些都可以在一起用嘛，对吧，只是用户选择罢了"。
#[cfg(test)]
mod subtitle_cc_tests {
    use super::*;

    fn track(id: u64, lan: &str, lan_doc: &str, is_ai: bool) -> SubtitleTrackModel {
        SubtitleTrackModel {
            id,
            lan: lan.to_string(),
            lan_doc: lan_doc.to_string(),
            url: format!("//aisubtitle.hdslb.com/bfs/subtitle/{id}.json"),
            is_ai,
        }
    }

    /// 真实形态的两条轨道：一条用户上传的人工 CC + 一条 AI 字幕。
    fn human_and_ai() -> Vec<SubtitleTrackModel> {
        vec![
            track(101, "zh-CN", "中文（中国）", false),
            track(202, "ai-zh", "中文（自动生成）（AI）", true),
        ]
    }

    #[test]
    fn human_and_ai_tracks_share_one_menu() {
        let items = subtitle_menu_labels(&human_and_ai(), 0);
        assert_eq!(items.len(), 3, "「关闭字幕」+ 人工 + AI，共三条：{items:?}");
        assert_eq!(items[0].label, SUBTITLE_OFF_LABEL);
        assert!(items[0].checked, "current=0（关闭）时首项带勾");
        assert_eq!(items[1].label, "中文（中国）", "人工字幕原样入列");
        assert!(!items[1].checked);
        assert_eq!(items[2].label, "中文（自动生成）（AI）", "AI 字幕同列、带（AI）");
        assert!(!items[2].checked);
        // 用户要的是"两种都能选"：断言两类**同时**在，而不是只剩一类。
        assert!(items.iter().any(|i| i.label.contains("（AI）")));
        assert!(items.iter().any(|i| !i.label.contains("（AI）")));
    }

    #[test]
    fn selecting_each_kind_marks_exactly_that_row() {
        // 选人工字幕
        let items = subtitle_menu_labels(&human_and_ai(), 1);
        assert_eq!(items.iter().filter(|i| i.checked).count(), 1);
        assert!(items[1].checked && !items[0].checked && !items[2].checked);
        // 选 AI 字幕
        let items = subtitle_menu_labels(&human_and_ai(), 2);
        assert_eq!(items.iter().filter(|i| i.checked).count(), 1);
        assert!(items[2].checked && !items[0].checked && !items[1].checked);
    }

    #[test]
    fn duplicate_labels_are_disambiguated_by_language_code() {
        // 同一个 lan_doc 出现两次（不同语言码）：回调只能拿 label，不去重就会
        // 把第 2 条的点击解析成第 1 条 → 选错轨道。
        let tracks = vec![
            track(1, "zh-CN", "中文（自动生成）", true),
            track(2, "zh-Hans", "中文（自动生成）", true),
        ];
        let items = subtitle_menu_labels(&tracks, 0);
        assert_eq!(items[1].label, "中文（自动生成）");
        assert_eq!(items[2].label, "中文（自动生成） · zh-Hans");
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        let mut uniq = labels.clone();
        uniq.sort_unstable();
        uniq.dedup();
        assert_eq!(uniq.len(), labels.len(), "label 必须逐项唯一：{labels:?}");
    }

    #[test]
    fn empty_lan_doc_falls_back_to_lan() {
        let tracks = vec![track(7, "zh-TW", "", false)];
        let items = subtitle_menu_labels(&tracks, 1);
        assert_eq!(items[1].label, "zh-TW");
    }

    #[test]
    fn button_state_follows_track_count_and_index() {
        // 无轨道：禁用 + 说明文案（不是"点了没反应"）
        assert_eq!(subtitle_button_state(0, 0), (false, false, "当前视频无字幕"));
        assert_eq!(subtitle_button_state(0, 1), (false, false, "当前视频无字幕"));
        // 有轨道但关着字幕：可用、不高亮
        assert_eq!(subtitle_button_state(2, 0), (true, false, "字幕"));
        // 选中两条轨道中的任一条：高亮
        assert_eq!(subtitle_button_state(2, 1), (true, true, "字幕"));
        assert_eq!(subtitle_button_state(2, 2), (true, true, "字幕"));
        // 索引越界（轨道表刚换、索引还没跟上）：可用但**不**显示成"开着"
        assert_eq!(subtitle_button_state(2, 3), (true, false, "字幕"));
    }

    /// 圆角"两级 + 一条指示条"的单点化：控件档只允许 6，浮层底板只允许 10，
    /// 缓冲细条只允许 2；且 `control_corner()` 写出去的就是控件档。
    ///
    /// 这条测试的作用是**防止再次漂移**：用户抱怨的正是"同一排里有的圆有的方"，
    /// 而漂移的来源就是各调用点写各自的字面量（4 / 10 / 6 混用）。
    #[test]
    fn radius_language_is_single_sourced() {
        assert_eq!(PlayerWindow::CONTROL_RADIUS_PX, 6.0);
        assert_eq!(PlayerWindow::PANEL_RADIUS_PX, 10.0);
        assert_eq!(PlayerWindow::BUFFER_BAR_RADIUS_PX, 2.0);
        let dbg = format!("{:?}", PlayerWindow::control_corner());
        assert!(
            dbg.contains("ControlCornerRadius"),
            "control_corner() 必须写 ControlCornerRadius：{dbg}"
        );
    }
}

/// WinUI 标题栏标准高度（DIP）：与 WinUI TitleBar Standard 高度一致。
/// 标题栏作为**独立叠加层**放在 root 顶部（不占布局行）——实测 TitleBar
/// 控件参与 grid 行布局会让所在 grid 的 measure 拿到 Infinity 约束，STAR 行
/// 退化为按内容高度（封面 Image 撑出 3965px、播放后塌缩为 0，视频高度抖动）。
/// 内容区（body）用 padding-top 留出此高度，避免被标题栏盖住。
const TITLEBAR_H: f64 = 32.0;

/// 评论区**单次渲染**的软上限（主评论 + 楼中楼回复各自独立计）。
///
/// ⚠️ 这不是"用户能看到多少条"的上限 —— 2026-10-24 起评论区已走 `ItemsRepeater`
/// 虚拟化，视图只构建可见项，所以**内存不再随条数线性增长**，历史遗留的
/// "300 条封顶"已删除（用户明确要求：要看就从头看到尾，不能砍掉）。
///
/// 保留这个常量只用于**单帧 reconcile 的批大小**：一次渲染里最多把这么多条
/// 数据交给 repeater（其余下一帧继续），避免"几千条一次性过一遍 diff"把一帧
/// 拉长。它不影响最终能加载到多少条。
const COMMENTS_RENDER_BATCH: usize = 300;

/// 滚动加载阈值（DIP）：列表滚动到距底部这么近时自动拉下一页。
/// 判据是 `vertical + viewport_height >= extent_height - SCROLL_LOAD_MARGIN`
/// （`ScrollOffsets` 全部为 DIP），阈值给一屏左右的高度，用户滑到底之前
/// 下一页就已经在路上了。
const SCROLL_LOAD_MARGIN: f64 = 160.0;

/// 自愈候选源全部失败后，"重拉 play_url" 的最小间隔（ms）。
///
/// 那段逻辑跑在 500ms 轮询里：候选源（主源 / 官方直链 / 兜底镜像）都失败通常意味着
/// **不是 CDN 问题而是 B 站接口层风控**（`code=87008/-352` 之类），此时换线路、
/// 换镜像全都无效，每半秒重拉一次只会把风控越踩越深。节流到 30 秒一次。
const HEAL_RELOAD_INTERVAL_MS: u64 = 30_000;

/// WinUI 标题栏文本：标题超长时截取前 N-1 个字符并以 "!" 收尾（感叹号省略），
/// 避免长标题把自绘标题栏挤爆。按字符数截断（中文/emoji 均为一个 char），
/// 不看像素——够用即可。WinUI 自带省略号截断，用户要的是感叹号风格。
fn title_bar_text(title: &str) -> String {
    const MAX_TITLE_CHARS: usize = 48;
    if title.chars().count() > MAX_TITLE_CHARS {
        let mut s: String = title.chars().take(MAX_TITLE_CHARS - 1).collect();
        s.push('!');
        s
    } else {
        title.to_string()
    }
}

// 浮窗底板走 `kit::panel_bg()`（实底面板色，跟随系统明暗）。旧实现用 kit::card_bg()
// （a=0 全透明）导致"寂寞"空窗，后来改成写死的不透明深色——那在浅色主题下就是
// "深色浮窗压深色文字"，一个字都读不出来。面板底和它上面的文字必须一起跟随主题。

/// 播放器 UI 状态（轮询 Erika 刷新）
#[derive(Clone, PartialEq)]
pub struct PlayState {
    pub is_playing: bool,
    pub position: f64,
    pub duration: f64,
    pub volume: f64,
    pub rate: f64,
    pub danmaku_on: bool,
    /// 缓冲中（open/拉流中，未就绪）
    pub buffering: bool,
}

impl Default for PlayState {
    fn default() -> Self {
        Self {
            is_playing: false,
            position: 0.0,
            duration: 0.0,
            volume: 1.0,
            rate: 1.0,
            danmaku_on: true,
            buffering: false,
        }
    }
}

/// 请求状态（旧 `MutationState` 的本地等价物）。
///
/// 新版 reactor 删除了 `MutationState`/`use_mutation`：这里用一个普通枚举把
/// 「空闲 / 进行中 / 成功 / 失败」建模为组件字段 + 消息，语义与旧实现一致
/// （`Success(_)` 仍被用作「详情/评论/弹幕等数据已就绪」的信号）。
#[derive(Clone, PartialEq)]
pub enum ReqState<T> {
    Idle,
    Loading,
    Success(T),
    Error(String),
}

impl<T> Default for ReqState<T> {
    fn default() -> Self {
        Self::Idle
    }
}

impl<T> ReqState<T> {
    fn loading() -> Self {
        Self::Loading
    }
    fn is_success(&self) -> bool {
        matches!(self, Self::Success(_))
    }
    fn is_loading(&self) -> bool {
        matches!(self, Self::Loading)
    }
    fn error(&self) -> Option<&str> {
        match self {
            Self::Error(e) => Some(e.as_str()),
            _ => None,
        }
    }
}

/// 「成功且无净荷」——旧 `MutationState::Success(())` 的等价物。
///
/// 写成**具体类型**的自由函数而不是 `impl<T> ReqState<T>::ok()`：后者要让
/// `T` 参与推断，而 `req_ok()` 的调用点全都不带类型标注，泛型版会报
/// `expected type parameter T, found ()`（旧实现里 `MutationState` 是**非泛型**
/// 枚举，`Success` 恒为 `Success(())`）。需要泛型 `loading()` 的地方仍用
/// `ReqState::<T>::loading()`。
fn req_ok() -> ReqState<()> {
    ReqState::Success(())
}

/// 操作栏账号动作（点赞/投币/分享）：真实接口，状态反馈到按钮
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayAction {
    Like,
    Coin,
}

/// 分享面板操作项（本地操作，无需登录；参考 PiliPlus actionShareVideo）
#[derive(Clone, Copy)]
pub enum ShareAction {
    CopyLink,
    CopyPrecise,
    CopyText,
    OpenBrowser,
}

// ===================== 交换链桥（Erika ↔ 新版 reactor） =====================
//
// 旧 API：`SwapChainPanel::panel_native_raw()` 拿 `ISwapChainPanelNative*`，
// 交给 `Player::attach_panel(raw, ..)`；Erika 自建 composition 交换链后由它
// 自己 `ISwapChainPanelNative::SetSwapChain`。
//
// 新 API：`ElementRef<SwapChainPanel>` **不再暴露原生面板指针**，只提供
// `request_set_swap_chain(IUnknown, cb)` / `request_clear_swap_chain(cb)`
// ——方向反了（宿主把交换链交给面板）。
//
// 下面的 [`PanelProxy`] 在两者之间搭桥：它实现最小 `ISwapChainPanelNative`
// vtable，把 Erika 的 `SetSwapChain(chain)` 调用**转发**给新版 reactor 的
// `request_set_swap_chain(chain)`（`SetSwapChain(null)` → `request_clear_swap_chain`）。
// 因此 `Player::attach_panel(代理指针, ..)` 依然可用，且最终交换链仍由新版
// reactor 挂到真实 SwapChainPanel 上。
//
// 安全性契约（`unsafe` 依据）：
// - 代理对象的地址在 `PlayerWindow` 生命周期内稳定（`Box` 持有），且
//   **声明顺序在 `player` 之后**（字段按声明序 drop），保证 `Player` 先析构：
//   Erika 的 `detach_surface` 仍会经代理调用 `SetSwapChain(null)`，此时代理必
//   须仍存活。
// - vtable 与代理对象都只在 UI 线程使用（Erika 的 d3d11 renderer 在
//   `attach_surface` / `detach_surface` / `resize_surface` 时同步调用）。
// - `set_swap_chain` 收到的交换链是**借用**（Erika 未 AddRef），转发前必须
//   先 AddRef 得到一份自有引用（`IUnknown::clone`），再交给 reactor。

/// 最小 `ISwapChainPanelNative` vtable 布局（COM 约定：前 3 项为 IUnknown）。
#[repr(C)]
struct PanelProxyVtbl {
    base: windows_core::IUnknown_Vtbl,
    set_swap_chain: unsafe extern "system" fn(*mut c_void, *const c_void) -> i32,
}

/// 面板代理对象（vtable 指针必须在首位，`this` 即指向本结构）。
#[repr(C)]
struct PanelProxy {
    vtbl: *const PanelProxyVtbl,
    /// 真实面板引用（转发目标）。只在 UI 线程使用。
    surface: ElementRef<SwapChainPanel>,
}

unsafe extern "system" fn proxy_query_interface(
    _this: *mut c_void,
    _iid: *const windows_core::GUID,
    out: *mut *mut c_void,
) -> windows_core::HRESULT {
    // Erika 从不 QI 面板对象；明确返回 E_NOINTERFACE。
    if !out.is_null() {
        // SAFETY: out 非空且调用方保证可写。
        unsafe { *out = null_mut() };
    }
    windows_core::HRESULT(0x8000_4002u32 as i32)
}

unsafe extern "system" fn proxy_add_ref(_this: *mut c_void) -> u32 {
    // 代理是窗口级静态存活对象，引用计数无意义（永不释放）。
    2
}

unsafe extern "system" fn proxy_release(_this: *mut c_void) -> u32 {
    1
}

/// 把 Erika 的 `ISwapChainPanelNative::SetSwapChain(chain)` 转发给新版 reactor。
/// `chain` 为空 = 摘链。
unsafe extern "system" fn proxy_set_swap_chain(this: *mut c_void, chain: *const c_void) -> i32 {
    if this.is_null() {
        return 0x8000_4005u32 as i32; // E_UNEXPECTED
    }
    // SAFETY: this 由本文件创建，恒为 `PanelProxy` 且存活于窗口生命周期内。
    let proxy = unsafe { &*(this as *const PanelProxy) };
    let raw = chain as *mut c_void;
    // SAFETY: 借用 → 自有：`from_raw_borrowed` 不 AddRef，`clone()` 会 AddRef。
    // 新版 windows-core 把它降为 `Interface` trait 的方法（`IUnknown` 上不再有
    // 同名关联函数），故经 trait 路径调用；指针先绑定到局部量，借用才有生命周期。
    let borrowed = unsafe { <windows_core::IUnknown as windows_core::Interface>::from_raw_borrowed(&raw) };
    match borrowed {
        Some(unknown) => {
            let owned = unknown.clone();
            let _ = proxy.surface.request_set_swap_chain(owned, |_| {});
        }
        None => {
            let _ = proxy.surface.request_clear_swap_chain(|_| {});
        }
    }
    0 // S_OK
}

static PANEL_PROXY_VTBL: PanelProxyVtbl = PanelProxyVtbl {
    base: windows_core::IUnknown_Vtbl {
        QueryInterface: proxy_query_interface,
        AddRef: proxy_add_ref,
        Release: proxy_release,
    },
    set_swap_chain: proxy_set_swap_chain,
};

// ===================== 组件消息 =====================
//
// 事件回调只能排队消息，`update` 改状态；改完自动重新 `view`。
// 需要 `spawn_background`（后台干完活回 UI 线程）→ 整个枚举必须 `Send`。
/// 播放窗口消息。
#[derive(Clone)]
pub enum PlayerMsg {
    /// 外观（材质 / 浓度 / 透明度 / 边框 / 圆角）已变更：重绘一次即可，
    /// `view()` 自己会重新读 `crate::prefs::appearance::get()` 并发布窗口视觉。
    AppearanceChanged,
    // ── 交换链 / 窗口 ──
    /// SwapChainPanel 事件：Metrics（尺寸/缩放）或 Rendering（每帧）
    Surface(SwapChainPanelEvent),
    /// 尺寸去抖到期：真正重建交换链/缩放画面
    SurfaceResize,

    // ── 生命周期 ──
    /// 视频切换（相关视频/结束横幅/合集/分P列表）
    SetBvid(String),
    /// 详情加载完成
    DetailDone(Res<()>),
    /// 详情加载失败后用户点"重试"：**重新拉 detail**（不是复用旧 URL 再 open）
    ReloadDetail,
    /// 播放 URL 后台预探测完成（仅诊断参考）
    ProbeDone(bool),
    /// **候选链后台准备完成**（`playback::prepare_candidates` 已写回缓存）。
    ///
    /// 负载 = 准备时用的键（`"video#audio"`）：只用于清掉 `prep_inflight` 记账，
    /// 顺便把"这批候选对应哪对地址"说清楚——期间用户切了视频/画质的话，键对不上，
    /// 清位后由 `maybe_open` 按新地址重新走一遍。
    ///
    /// 收到后立刻重跑一次 `maybe_open`：**开播的提交点就在这里接上**——候选没备好
    /// 时 `maybe_open` 只起准备就返回（绝不在 UI 线程测速），备好后的那一拍才真正
    /// 提交 open。
    SourcesReady(String),
    /// 用户点播放（播放请求 +1 → 触发 open）
    RequestPlay,

    // ── 播放状态 ──
    //
    // 已删除的五个**从未被构造**的变体（编译器 dead-code 警告指名，本次清理）：
    //   · `SetPlayState(PlayState)` —— 整值替换 `play_state`。现在的所有写入点
    //     都在组件自己的 `update` / `poll_tick` 里直接改字段（`poll_tick` 每
    //     500ms 重建 `play_state` 快照），不需要绕一圈消息。
    //   · `SetBuffering(bool)` —— 同上，`buffering` 由 `poll_tick` 与
    //     `open_settled` 直接落字段。
    //   · `SetSwitchNotice(Option<String>)` —— 过渡提示直接写 `switch_notice`
    //     字段（`switch_qn_request` / policy 动作 / `StreamFailed` 三处）。
    //   · `SetEnded(bool)` —— `ended` 由 `poll_tick` 的结束判定与 `maybe_open`
    //     的"用户重新点播放"分支直接写。
    //   · `ToggleMute` —— 从未被构造（控制条上没有静音按钮，M 键在新库也无法
    //     注册）；要静音就用音量滑块，或按 ↓ 把音量减到 0。
    // 保留它们只会让读者以为"还有一条消息路径"，故连 update 分支一起删除。
    /// 仅置 is_playing（乐观反馈）
    SetPlaying(bool),
    /// 仅置倍速
    SetRate(f64),
    /// 仅置音量
    SetVolume(f64),
    /// 音量**增量**（↑/↓ 快捷键）。必须是增量而不是渲染期算好的绝对值：
    /// 加速键闭包只在重渲染时才重建，闭包捕获的绝对值会在同一渲染帧内的
    /// 连续按键里反复发同一个目标值（按第二下等于没按）。增量由 `update`
    /// 在 UI 线程读**内核当前音量**后叠加。
    AdjustVolume(f64),
    /// 仅置弹幕开关
    SetDanmakuOn(bool),
    /// 画质切换（AUTO_QN = 进自动模式）
    SetQn(u64),
    /// **视频编码切换**（AVC / HEVC / AV1）。
    ///
    /// 与 [`Self::SetQn`] 是**同一类操作**：重拉 playurl → 记位置 → 重建流 →
    /// Ready 后 seek 回位。区别只是重拉时从同一个 `dash.video[]` 里选另一条流
    /// （B 站对同一清晰度同时下发三条），且画质沿用当前实际档。
    ///
    /// ⚠️ 实现上是**照着 `switch_qn_request` 抄的一份**（约 70 行），不是共用
    /// 同一条（2026-10-06 审查指出）。这正是 `api::video::stream_sort_key` 的
    /// 文档所批评的"内联写两份 → 上一次就不一致"。两份目前逐行一致，但**没有
    /// 任何机制保证它们继续一致**；要合并时应把「取续播位 / 记 `switch_playing`
    /// / `opened_once` / 后台取流」抽成一个共用函数，而不是继续抄。
    ///
    /// 为什么**不需要内核新能力**：内核那个「零缓存丢失换源」只适用于**换 CDN
    /// host**（同一条 URL、字节完全相同）。换编码是**不同 URL、不同字节**，物理上
    /// 必须重建解码器与缓冲 —— 与画质切换同一性质，所以复用它就够。
    SetCodec(crate::model::Codec),
    /// 分P 切换
    SetPage(u64),
    /// 弹幕时间线后台拉取完成（数据已写进 Arc 槽，UI 线程消费）
    DanmakuDone(Res<()>),
    /// 画质/分P 新流地址已就绪（detail 已回写）→ 重开
    ///
    /// 载荷 = playurl 返回的**权威时长（秒）**。它必须跟着消息走，不能靠
    /// 共享槽：消息是后台线程 → UI 线程唯一的正规通路，而时长需要在
    /// `maybe_open`（也就是内核开始报 position 之前）就位。
    StreamReady(Option<f64>),
    /// 画质/分P 拉流失败
    StreamFailed(String),
    /// 自愈链耗尽后"按 default 重拉 play_url"的**后台**结果。
    ///
    /// 重拉是一次网络往返（慢网数秒），绝不能同步跑在 UI 线程上（消息泵会被
    /// 堵死，整窗卡住）。后台线程拉完把新 URL 写回 detail，回这条消息：
    /// `Ok(Some(提示))` = 成功且原镜像被临时降级（要落一条浮层提示）；
    /// `Ok(None)` = 成功；两种都重新走 `maybe_open`（此时 deadline/候选链
    /// 都按新 URL 重建）。`Err` = 失败，只记日志。
    HealReload(Res<Option<String>>),
    /// 全屏（窗口去边框 + 铺满显示器）
    SetFullscreen(bool),
    /// 「铺满窗口」：只收起右侧信息栏/简介，**窗口本身保持普通窗口**
    /// （`SetFullscreen(false)` 时的那个状态）。
    SetPanelCollapsed(bool),
    /// 500ms 播放轮询（自唤醒链）
    Poll,
    /// 1s FPS/诊断采样（自唤醒链）
    Fps,
    /// open 提交后的 100ms 收尾（原 timer100）
    OpenSettled,
    /// 重开后恢复渲染（policy 重开路径的一次性 100ms）
    ResumeRender,
    /// 50ms 内核就绪探测（自唤醒链；见 [`OPEN_READY_PROBE_MS`]）。
    ///
    /// 只在"有一次开播/续播欠账"期间存在，内核一离开 `Opening` 就把
    /// seek/play 交出去然后自行停链。
    OpenReadyProbe,

    // ── 控制条显隐 ──
    /// 视频区/控制条上有指针移动
    ControlsActivity,
    /// 1s 静止检查（自唤醒链）
    ControlsTick,
    /// 200ms 离开延迟确认
    ControlsExit,

    // ── 诊断 ──
    SetDiagOpen(bool),
    /// **在流诊断浮层里切换选路模式**（自适应 / 手动）。
    ///
    /// 用户要求"面板里也提供『自适应』这个选项"：播放中不必跑设置页。
    /// 处理时**只写模式真源**（`cdn::switch_mode`，与设置页是同一个入口 +
    /// 同一份映射），面板里**不另存一份状态**；也**不做任何探测**——探测由
    /// `prefs::net_adaptive` 按既有的触发式规则自己决定（切换不额外测一次）。
    RouteModeChanged(Mode),
    // ⚠️ 原 `SetDiagNet(Box<NetworkDiag>)` 已删除（2026-10-24 性能专项）：
    // 每条消息都会触发一次整窗 `view()` + 全量 reconcile，而网络快照是
    // `Fps` 分支里 `fps_tick()` 的返回值——同一个 `update` 里直接写
    // `self.diag_net` 即可，不必再绕一条消息（那等于每秒多一次整窗重建）。
    SetDiagStats(Box<DiagSnapshot>),

    // ── 字幕 ──
    SubtitleSelect(usize),
    // （原 `SetSubtitleStyle(Box<SubtitleStyle>)` 已删除：样式面板全面改为
    //  "回调只排队标量、样式构造在 update 里做" 之后，这个整份样式的消息
    //  再无构造点，只留下一个永不触发的 update 分支。整份样式的应用路径仍在
    //  `PlayerWindow::apply_subtitle_style`，由下面每个标量变体共用。）
    SetStyleOpen(bool),
    SetColorPickerOpen(bool),
    /// ── 字幕样式面板的**标量**调节（滑块 / 粗体开关 / 色块 / 取色器）──
    ///
    /// 这些回调整体必须是 `captureless` 映射（`cx.callback(|v: f64|
    /// PlayerMsg::SubtitleFontScale(v))`），才能拿到跨帧稳定的 `Callback`
    /// identity：reactor 的 `ComponentContext::callback`
    ///（`core/component/mod.rs` 的 `ComponentContext::callback`，1033-1041 行）
    /// **只对 `size_of::<F>() == 0` 的闭包**
    /// 发放稳定 identity（`Callback::new_identified`），捕获了环境则
    /// `Callback::new_with_acceptance` → `identity = None`。
    ///
    /// 而 `Callback::PartialEq`（`element.rs` 的
    /// `impl<T> PartialEq for Callback<T>`，2445-2454 行）是
    /// `Rc::ptr_eq(callback) || identity 相等`——identity 为 None 时**只能靠
    /// `ptr_eq`**，即"同一个 Rc 克隆出来的才相等"。旧实现把「克隆 style 快照 →
    /// 改字段 → `on_change.call(新 style)`」整段写在捕获了 `base` 的闭包里，
    /// 于是每个渲染帧都新建一个 `Rc` → 每帧都不相等 →
    /// ① 每个 Slider/ComboBox/ColorPicker/ToggleSwitch 的 native 事件处理器
    ///    每次重渲染都重新 detach/attach（播放中每 500ms 必有一次重渲染，
    ///    拖动/选色会被 reconciliation 打断）；
    /// ② 面板层的 diff 永远认为"变了"，整块面板被重建。
    ///
    /// 改为"回调只排队标量、样式构造收拢到 `update`"——既满足本文件开头的
    /// 组件契约（回调只 `cx.message`/`cx.callback` 排队），又天然拿到稳定
    /// identity。**不要再把这些逻辑写回渲染期闭包。**
    SubtitleFontScale(f64),
    SubtitleOutlineWidth(f64),
    SubtitleShadowDepth(f64),
    /// 底部位置（DIP，滑块给 f64，落状态时取整）
    SubtitleMarginV(f64),
    SubtitleBold(bool),
    /// 预设色块（0xRRGGBBAA）
    SubtitleColorPreset(u32),
    /// 取色器（ColorPicker）选中的任意色
    SubtitleColorRgba(Color),
    ResetSubtitleStyle,

    // ── 弹幕样式 / 弹幕发送 ──
    // （原 `SetDanmakuStyle(Box<DanmakuStyle>)` 已删除，理由同 `SetSubtitleStyle`）
    SetDanmakuStyleOpen(bool),
    /// 弹幕样式面板的标量调节（理由同上面字幕那组）
    DanmakuFontSize(f64),
    DanmakuOpacity(f64),
    DanmakuOutlineWidth(f64),
    /// 阴影档位（0=无 / 1=柔和 / 2=中等 / 3=强）
    DanmakuShadowDepth(i32),
    ResetDanmakuStyle,
    SetDanmakuInputOpen(bool),
    SendDanmaku,
    DanmakuTyped(String),
    DanmakuSendDone(Res<()>),

    // ── 评论区 ──
    /// 主评论列表滚动到近底（滚动观察回调排的消息）→ 自动拉下一页
    CommentAutoLoad,
    CommentSort(u32),
    /// 主评论页拉取完成（列表/游标已由后台线程写回各自 Arc 槽）
    CommentPageDone(Res<()>),
    /// 打开某条评论的楼中楼。载荷是 `rpid`（标量）而非整条 `CommentItem`——
    /// 渲染期为构造 `'static` 闭包深拷贝整条评论（几百条 × 8+ 次堆分配，
    /// 每次渲染一遍）是纯浪费；`open_thread` 用 `comment_by_id` 取回同一条。
    OpenThread(i64),
    CloseThread,
    /// 回复列表滚动到近底 → 自动拉下一页（同 `CommentAutoLoad`）
    ReplyAutoLoad,
    /// 楼中楼回复页拉取完成（同上）
    ReplyPageDone(Res<()>),
    CommentTyped(String),
    SendComment,
    ReplyTyped(String),
    OpenReply((i64, i64, String)),
    SendReply,
    CancelReply,
    CommentSendDone(Res<()>),
    /// 点赞 / 取消赞一条评论（toggle：按当前状态翻面）。
    LikeComment(i64),
    /// 点赞请求回来（`Err` 时前端回滚到点之前的状态）。
    CommentLikeDone((i64, Result<(), String>)),
    /// 展开 / 收起一条过长评论的正文（官方客户端的「查看更多」）。
    ToggleCommentExpanded(i64),
    /// 点头像打开该评论者的 UP 空间（`mid`）。
    ///
    /// 传 `mid` 而不是 `CommentItem`：事件闭包只捕获一个数字即可，不必把整条
    /// 评论（正文可能几百字）拖进回调里。
    OpenCommenterUp(i64),
    SetActiveTab(u32),

    // ── 账号互动 ──
    Toview,
    ToviewDone(Res<()>),
    Action(PlayAction),
    /// **必须带着发起请求时的 bvid**：互动状态是"某个视频的"属性，回写前要
    /// 比对当前 bvid，否则切视频后旧响应会污染新视频的点赞/投币状态与计数
    ///（本条链此前唯独缺了这道防护——detail/danmaku/subtitle 等都有）。
    ActionDone(String, Res<PlayAction>),
    /// 同 `ActionDone`：带发起时的 bvid（互动状态查询结果）
    RelationDone(String, Res<(bool, bool, bool)>),
    ShareAction(ShareAction),
    SetShareFeedback(Option<String>),
    ToggleFollow,
    /// 带发起时的 **fid**（UP 主 mid）：关注状态属于某个 UP 主，切视频后
    /// 旧响应不能写到新视频的 `followed` 上。
    ///
    /// 载荷是 [`RelationState`]（关注 / 拉黑两态）而不是裸 `bool`——拉黑态必须
    /// 与"未关注"区分开，否则按钮会显示一个点了必然报错的「＋ 关注」。
    FollowQueryDone(u64, Res<RelationState>),
    /// 同 `FollowQueryDone`：带发起时的 fid
    FollowDone(u64, Res<()>),
    // ⚠️ 原来这里有 `ToggleFav`（开/关收藏面板）。收藏面板改用原生 `Flyout`
    // 后不再有"开/关"状态，消息随之删除。
    FavLoad,
    FavLoaded(Res<Vec<FavFolderModel>>),
    AddFav(u64),
    /// 带发起时的 **aid**：收藏成功后的"星标实心 + 计数 +1"只对同一个视频有效。
    FavAddDone(u64, Res<()>),
    /// 反查"本视频在哪些收藏夹里"回来（带 aid 做陈旧响应判定）。
    FavProbeDone(u64, Res<FavProbe>),
    /// 取消收藏（用户反馈：已收藏时再点按钮应**直接取消**，而不是又弹收藏夹面板）
    RemoveFav,
    /// 取消收藏请求回来（带 aid）
    FavRemoveDone(u64, Res<()>),
    /// 打开图片全屏查看（传图片 URL）。
    ///
    /// 用户反馈"评论图片不能放大看，体验很差"。评论列表里的图是缩略图
    /// （`decode_width(280)`），点开要用**原图**另开一层。
    OpenImage(String),
    /// 关闭图片查看器（点遮罩 / Esc / 打开失败时兜底关闭）
    CloseImage,
    /// 把当前查看的图片**存到用户图片库**（用户 2026-09-29："点开大图之后要能
    /// 保存"）。只带 URL —— 保存不需要知道是哪条评论的哪张图。
    SaveImage(String),
    /// 保存结果回来（`Ok` = 完整路径）。
    ///
    /// 单列一条消息而不是把结果塞回 `ReqState`：图片查看器是**常驻浮层**、不参与
    /// 任何列表的状态机，而"上次保存到哪了"只有一个消费者（那条提示文本）。
    ImageSaved(Result<String, String>),
    /// 用系统默认浏览器打开外链（评论正文里的链接）。
    OpenUrl(String),
    /// 打开 B 站视频链接（**App 内**跳播放窗，不给浏览器）。
    ///
    /// 与 `OpenUrl` 分开成两条消息：跳转方向不同（B 站内 vs 外站）且后续处理
    /// 很可能不一样（站内可能要等详情失败后回落浏览器），在渲染侧就分开比在
    /// update 里用 `Option` 判来源更不容易漏。
    OpenBilibiliVideo(Option<String>, Option<u64>),

    // ── 其它 UI ──
    SetDragTip(u32),
    /// 拖动进度条后「松手」短定时器到期（见 [`DRAG_RELEASE_IDLE_MS`]）。
    ///
    /// 只做一件事：把停稳后的最终位置提交成一次 seek。**不跑整个 `poll_tick`**
    /// ——那条 500ms 链的节奏不能被拖动值流打乱（每次值变化都重排它会让
    /// 策略/诊断采样频率翻倍）。
    DragRelease,
    SetCoverHover(bool),
    /// 指针停在进度条上（`Slider` 自身没有指针事件，由包一层的 `Border` 上报）
    SetSliderHover(bool),
    /// 指针在进度条上的局部 x（DIP，`PointerEventInfo.x`）：hover（未拖拽）时
    /// 气泡时间点由它换算——"鼠标放哪指哪"（任务 ② 的 hover 跟随）。
    SetSliderHoverPos(f64),
    /// 详情就绪后后台拉回的进度条预览雪碧图计划（`None` = 无预览/拉取失败，
    /// 气泡保持纯时间文字；**不重试**）。
    ///
    /// 载荷必须 `Send`（消息经 sender / spawn_background 跨线程传递），故用
    /// `Arc` 而非 `Rc`——UI 线程存 `Option<Arc<SpritePlan>>`，后台解码任务
    /// `Arc::clone` 共享同一份计划（零拷贝），渲染期 `.as_ref()` 读。
    SpritePlanReady(Option<Arc<SpritePlan>>),
    /// 后台解码完成（或失败）的一批帧：`(frame, PNG字节)` 与 `page` 结对，
    /// 键 `(page, frame)` 与 `SpriteFrameCache` LRU 一致——快速拖动时消息返回
    /// 时目标格可能已前进，**键必须随帧走**，不能从窗口状态推（会错位）。
    /// 空表 = 失败：仅复位解码去重位，气泡降级纯时间。
    SpriteFramesReady {
        page: usize,
        frames: Vec<(usize, Arc<[u8]>)>,
    },
    /// 相关视频列表的 hover 归属变化：`(bvid, 是否进入)`。
    ///
    /// 载荷带**被划过/被离开的卡身份**而不是 `None`：指针从 A 卡移到 B 卡时
    /// A 的退出事件可能迟于 B 的进入事件到达，`None` 载荷会把 B 的新归属误清
    /// （表现为"划过一张高亮全灭"）。判定收在 `hover_owner_after`（纯函数，
    /// 单测锁定）：`hovered=false` 只在当前归属**仍是该卡**时才清空。
    SetRelatedHover {
        bvid: String,
        hovered: bool,
    },
    /// 播放结束推荐卡的 hover 归属变化（同上；与相关视频列表分开存）。
    SetEndedHover {
        bvid: String,
        hovered: bool,
    },
    SetSbToast(Option<(String, Instant)>),
    /// 绝对 seek 到指定毫秒（空降助手"手动跳过"按钮；旧实现是渲染期闭包内
    /// 直接 `p.seek(end)`，新版渲染期不持有 Player 借用 → 排队到 update）
    SbSkipManual(u32),
    /// 相对 seek（键盘 ← / → 的 ±5s；旧实现是快捷键回调内直接
    /// `p.seek(p.position() ± 5.0)`，同上改为排队）
    SeekBy(f64),
    /// 播放/暂停切换（空格键 / 控制条播放键）
    ///
    /// 旧实现是回调闭包内直接操作 Player：在播 → `pause()`；已 open 过 →
    /// `play()`；否则递增播放请求触发 open。新版回调不能持 Player 借用，
    /// 把这段判定搬进 `update`。
    TogglePlay,
    /// 什么都不做。
    ///
    /// 新版事件回调是 `Callback<T>`（映射闭包**必须有返回值**），而有些分支
    /// 语义上就是"不排队任何消息"——旧实现的 `DispatcherTimer` 闭包可以直接
    /// `return`。这里有两条路：直接省略 `.on_*` 绑定（会丢掉订阅），或发一条
    /// 空消息。后者更安全，也让"忽略本次事件"的意图在代码里显式可见。
    Noop,
}

// ===================== 组件 =====================

/// 播放窗口组件（`Input` = 初始 bvid；可经 `window_bus` 开窗）。
pub struct PlayerWindow {
    // ── 输入 ──
    /// 当前视频 bvid（相关视频/合集切换会改写）
    bvid: String,

    // ── 播放器内核句柄（`!Send`，留 UI 线程） ──
    player: Rc<RefCell<Option<Player>>>,
    /// 交换链桥代理（字段顺序必须在 `player` 之后，保证 `Player` 先析构）
    panel_proxy: Option<Box<PanelProxy>>,
    /// 交换链面板是否已挂到内核上（`ensure_surface_attached` 成功置 true）。
    ///
    /// **内核创建不再等它**：`Player::new()` 只建 `PresenterRuntime`、不需要面板，
    /// 所以 `open` 可以在面板 realize 之前就提交（把网络开流窗口与窗口 realize
    /// 重叠掉）。但 `play` 必须等它——面板没挂就播只会有声音、屏幕仍黑。
    surface_attached: bool,
    /// SwapChainPanel 类型化引用（`observe_surface` / 挂链 / 摘链）
    surface: ElementRef<SwapChainPanel>,
    /// 面板合成缩放（DPI）：DIP → 物理像素换算
    surface_scale: Rc<Cell<f32>>,
    /// 视频区**实测尺寸**（DIP，`on_surface` 每次 Metrics 都写）。
    ///
    /// 诊断浮窗浮在视频区之上，尺寸就该跟视频区走（`diag_panel_size`），而不是写死
    /// 420 宽：窗口大 → 面板大；窗口小 → 面板自动收缩到不溢出。首帧（还没测出来）
    /// 是 `(0, 0)`，公式对 0 取下限，不会算出 0 尺寸的面板。
    surface_size: Cell<(f64, f64)>,
    /// 待处理的可视尺寸（物理像素 + 同一份 DPI 缩放）；由 150ms 去抖 timer 消费。
    /// 缩放必须与尺寸一起带过去：内核用它换算弹幕/字幕视口（见 `Player::resize`）。
    pending_size: Rc<Cell<Option<(u32, u32, f64)>>>,
    /// 主评论列表 `ScrollViewer` 的类型化引用（无限滚动的滚动观察绑定它）
    comment_scroll_ref: ElementRef<ScrollViewer>,
    /// 楼中楼回复列表 `ScrollViewer` 的类型化引用（同上）
    thread_scroll_ref: ElementRef<ScrollViewer>,
    /// "已在近底区"的边沿标记：滚动观察回调只在**进入近底**时排一次
    /// `CommentAutoLoad`（避免每个滚动像素都排队）
    comment_scroll_armed: Rc<Cell<bool>>,
    /// 楼中楼回复列表的同款边沿标记
    thread_scroll_armed: Rc<Cell<bool>>,

    // ── 详情 ──
    /// 详情模型。**内层是 `Arc`**（`Option<Arc<VideoDetailModel>>`）：模型较大
    /// （`related` 20~40 项 × 6 个 String、`pages`、`collection`、`qualities`），
    /// 而渲染期每帧都要拿一份快照——`Arc::clone` 是 O(1)，深拷贝是 40~80 次堆
    /// 分配。写侧保持"整体替换"语义：修改走 `update_detail`（写时复制）。
    detail: Arc<Mutex<Option<Arc<VideoDetailModel>>>>,
    /// 当前期望详情的 bvid（防陈旧响应写回）：拉详情 fire 无 generation 机制，
    /// 快速连点相关视频 B→C 时 B 的慢响应晚到会把 C 的详情覆盖成 B 的
    ///（标题/相关视频错位）。fire 闭包写回前与它比对，过期即丢弃。
    expected_bvid: Arc<Mutex<String>>,
    detail_error: bool,
    /// 详情请求状态（旧 `detail_mutation`）
    detail_state: ReqState<()>,

    // ── 播放状态 ──
    play_state: PlayState,
    /// **权威时长（秒）**，来自 playurl 的 `timelength`；`None` = 服务端没给。
    ///
    /// 这是 `clamp_duration` 的**第一优先来源**，一旦有值就完全压过内核的
    /// `Player::duration()`。理由见下方 `stable_duration` 的文档：内核那个探针
    /// 大多数时候报 0，真值出现与否不可预测，任何基于它的判据都是在猜。
    ///
    /// 用 `Rc<Cell<Option<f64>>>` 而不是裸 `f64`：需要一个"尚未拿到"的显式状态
    /// ——用 0 当哨兵的话，就无法区分"服务端说 0 秒"和"还没拿到"。
    api_duration: Rc<Cell<Option<f64>>>,
    /// 弹幕开关真实源：播放轮询每次用快照重建 play_state，若硬编码
    /// danmaku_on: true 会覆盖用户 toggle（"弹幕消失一下又重新出现"）。
    danmaku_enabled: Rc<Cell<bool>>,
    /// **单调缓冲前沿**（视频流，字节）：`max(cache_end)`，只增不减。
    ///
    /// 内核的 `cache_end` 是**当前 demux 窗口的末端**，seek 时整窗会搬到新
    /// 位置——直接拿它画缓冲条/百分比，用户就会看到"拖动进度条时缓冲条跟着
    /// 倒退"（用户 2026-09-14 反馈："缓冲只应该只增不减，除非我把整个窗口关掉
    /// 从头开始"）。缓冲的语义是"**已经下载到过哪里**"，与播放位置无关；
    /// 只有换视频（`reset_for_new_bvid`）才清零。
    max_video_cache_end: Rc<Cell<u64>>,
    /// 同上，音频流。
    max_audio_cache_end: Rc<Cell<u64>>,
    /// **单调前沿当前是否被冻结**（`true` = 因多实例并存而无法采信内核槽）。
    ///
    /// # 为什么需要这个标志（实测事故，2026-10-05）
    ///
    /// 症状：用户同时开了两个播放器，面板里「已缓冲（视频）0.0%（前沿 0.0）」，
    /// 而**同一张表**的「可跳转范围 0.0 – 35.2 MB」「累计下载 50.9 MB」
    /// 「文件大小 56.8 MB」全都自洽有数据 —— 上下两行自相矛盾。
    ///
    /// 根因（`[frontier] … 可信=false 实例=2` 直接给出）：`advance_cache_frontier`
    /// 的第一行 `if !diag_trusted() { return; }` 把前沿**永久**冻结在初始 0。
    /// 而 `diag_trusted()` 是**进程级**判据（`LIVE_PLAYERS <= 1`），被保护的
    /// `max_*_cache_end` 却是**实例级**观测值 —— 粒度错配，于是**多开一个播放器
    /// 就让所有窗口的缓冲条与缓冲%一起失效**。
    ///
    /// # 为什么不能直接删掉那个门控
    ///
    /// 删掉之后两个实例会各自采信同一个全局槽，A 可能读到 B 的 `cache_end`。
    /// 前缀是**单调值**，一旦被别人的大数值抬高就**不可逆**（自己的真实前沿之后
    /// 永远追不上）→ 缓冲条一直虚高，用户会以为"缓冲够了"却在卡。**虚高的假数据
    /// 比 0 更坏**：0 至少看起来像"没数据"，而虚高看起来"正常"却骗人。
    ///
    /// # 所以这个标志的用途
    ///
    /// 让"**不可采信**"在界面上显示成"**不可采信**"，而不是伪装成 `0.0%` ——
    /// 后者会被读成"缓冲是零"，也就是"功能坏了"。冻结时面板改显
    /// 「—（多实例并存，不可采信）」，并提示关掉多余窗口即可恢复。
    frontier_frozen: Cell<bool>,
    /// 本轮是否已就"跨流残留"打过一条打点（见 `advance_cache_frontier`）。
    ///
    /// 与 `frontier_frozen` 的区别：那个说"**判定结果**"，这个说"**已经留过证据
    /// 了**"。污染可能连续持续几百帧，逐帧打点会把日志淹掉；所以每段污染只打
    /// 一次，恢复后清零。
    ///
    /// 初始 `false` = "还没打过点"，让**首次**污染就打出来（判据是
    /// `!swap(true)`：只有拿到 `false` 才打，打完置 `true`；数据恢复时 `store(false)`）。
    frontier_stale_logged: AtomicBool,
    /// 上一拍看到的视频 / 音频流总长（`0` = 服务端没报）。
    ///
    /// 用途是**跨拍识别内核槽换了流**（见 `note_stream_identity`，它同时会归零前沿）：同一条流的
    /// `content_length` 恒定，所以它变了就意味着槽被别的流接管了 —— 而单看同一拍
    /// 的 `cache_end` 与 `content_length` 是抓不到的（两者会同时还是旧值）。
    ///
    /// 分开两个流而不是合成一个：内核是独立 2 槽（0=视频 / 1=音频），"视频总长变了
    /// 音频没变"是正常情况（视频换源、音频缓存复用），合并会误判成换流而白白归零。
    last_video_content_len: AtomicU64,
    last_audio_content_len: AtomicU64,
    /// **下一拍的内核槽数据必然属于上一条流** —— 由 `reset_for_new_bvid` 置位，
    /// 由 `advance_cache_frontier` 消费后清掉。
    ///
    /// 为什么 `note_stream_identity`（靠"总长变了"）不够：两个视频
    /// 的文件大小**可以恰好相同**（同一集重播、同码率重转码的镜像）。那种情况下
    /// 总长信号静默失效，而那一拍的 `cache_end` 仍然来自上一条流。
    ///
    /// 与总长信号的关系：总长是**被动发现**（数据自己变了才知道），这个是**主动
    /// 声明**（宿主明确知道"我刚换了视频"）。两个都要 —— 前者能覆盖宿主不知道的
    /// 换流（自愈换源、多窗抢槽），后者能覆盖总长相同的换流。
    frontier_settle_next: Cell<bool>,
    /// **内核观测到的已确认时长**（秒，0 = 还没拿到可信值）。
    ///
    /// ⚠️ **这只是 `api_duration` 缺失时的兜底**，正常路径不走这里。
    ///
    /// 保留它的原因是：内核在**起播瞬间报的时长可能是错的**（原始事故，2026-10-04
    /// 日志，同一个视频 BV1t2Bv6tEf d）：
    /// ```text
    /// [157] Ready→Playing pos=0.39s
    /// [158] [poll] pos=0.39 dur=232.70   ← 错值（真实 2015.6s）
    /// [159] 1s: t=0.6/232.7s
    /// [164] [pos] 内核 pos=1.1s dur=232.7s
    /// ……几秒后……
    /// [末行] [pos] 内核 pos=290.1s dur=2015.6s   ← 真值
    /// ```
    /// 症状是用户看到的「刚点进来看进度条就已经满了，而且左边时间和右边总时长
    /// 对不上」——`maximum` 按 232.7 算，而真实时长是 2015.6，两者差 8.7 倍。
    ///
    /// **为什么不能直接信内核**：从 0 跳到 2015.6 的那一次，用户已经看着满条
    /// 的进度条好几秒了；而如果按"取最大值"，遇到真正更长的视频就会**卡在短值
    /// 上**（进度条永远走不满）。
    ///
    /// 判据 = **稳定观察期**：`dur` 连续 N 个 tick 完全不变才认。真实时长是常量，
    /// 不会逐帧抖；那个错值只存在几百毫秒（1~2 个 500ms tick）。
    stable_duration: Rc<Cell<f64>>,
    /// `clamp_duration` 的**候选值**（上次观测到的时长）与**观察次数**。
    ///
    /// 分开存而不复用 `stable_duration`：`stable_duration` 是"已确认的真值"，
    /// 候选是"还在观察、暂不一定可信"。混在一个字段里的话，"候选变了"和
    /// "真值被推翻"两种事件无法区分——而它们的处理完全不同（前者继续观察，
    /// 后者要退回"时长未知"）。
    duration_candidate: Rc<Cell<f64>>,
    duration_candidate_ticks: Rc<Cell<u32>>,
    /// 过渡提示（`switch_notice`）的出现时刻（ms）；0 = 当前没有提示。
    ///
    /// 用来给提示加**与网络状态无关的兜底淡出**：旧实现的清除条件挂在策略的
    /// `NotifySlow { clear: true }` 上，而那条要求"供给已恢复"——弱网下供给
    /// 长时间不恢复，一条"正在切换画质…"/"所选镜像多次失败…"就能挂屏几分钟，
    /// 用户看到的就是"卡在那个小提示上不动"（2026-09-14 反馈）。
    notice_set_at_ms: Arc<AtomicU64>,
    /// 倍速真实源：与弹幕开关同理——轮询重建会覆盖 rate（按钮跳回"1.00x"）。
    rate_ref: Rc<Cell<f64>>,
    /// 播放请求计数（渲染信号）：递增会让 `maybe_open` 重跑 open/play。
    /// 实时值另存 AtomicU32：open 完成的 100ms timer 读它判断"用户点过播放
    /// 才 play"，否则旧 timer 读到构建时的 0，把用户刚点的播放误判成 preload。
    play_requested: u32,
    play_req_atomic: Arc<AtomicU32>,
    /// open 已处理的播放请求数：区分"用户新点播放"与无关重跑
    last_handled_play_req: Arc<AtomicU32>,
    /// self-heal 换源后待补发 preload 的标记
    preload_pending: Arc<AtomicBool>,
    /// self-heal 换源续播：播放中 fatal（Error）换源重开后，poll 检测到 Ready
    /// 时补发 play + seek 回换源前位置（避免"进度归零 + 需重新点播放"）。
    resume_after_heal: Arc<AtomicBool>,
    heal_resume_pos_ms: Arc<AtomicU64>,
    /// open 失败自愈：候选源队列（主源/官方直链/兜底镜像）+ 重试游标
    retry_sources: Arc<Mutex<Vec<(String, Option<String>)>>>,
    retry_index: Arc<AtomicUsize>,
    /// 自愈阶梯一的开关：**当前这条 URL 是否已经给过"同 URL 重开"机会**。
    ///
    /// 阶梯一的语义见换源处的注释：第一跳是重开同一个 URL（PiliPlus 唯一恢复
    /// 动作），它**不推进候选游标**；只有它失败才落回候选链。`open` 提交成功
    /// 时与 `retry_index` 一起复位。
    same_url_retried: Arc<AtomicBool>,
    /// 自愈候选耗尽标志：耗尽后 poll 不再每 500ms 重复执行耗尽分支
    heal_exhausted: Arc<AtomicBool>,
    /// 耗尽后"重拉 play_url"的节流时间戳（ms）。
    ///
    /// 那一段在 500ms 轮询里，不加节流就是每半秒打一次 play_url —— 遇到**风控**
    /// （87008/-352 之类，换 CDN 完全无效）时等于一直踩风控，越试越坏。这里限成
    /// 30 秒一次。
    heal_reload_at: Arc<AtomicU64>,
    /// 画质"自动"模式（ABR 升降档的依据）：**由用户显式选择，绝不默认开启**。
    /// 初始值跟随设置页画质偏好；播放器画质菜单可临时切换，不回写偏好。
    ///
    /// **只有用户来源才有资格改写它**（见 [`QnSource`] / [`auto_qn_after_request`]）：
    /// policy 的自动升/降档走的也是画质切换通道，但**不碰**本标志——否则自动降
    /// 一次档就把 ABR 自己关掉了（`policy::decide` 第 3/4 步的 `auto_quality`
    /// 门禁失效）。
    auto_qn: Rc<Cell<bool>>,
    /// **本次（或即将）打开的视频流实际画质码**，供 `open_*_for_qn` 选 read-ahead 档。
    ///
    /// 为什么播放窗要自己存一份：`playback::Player::open_streams` 内部有
    /// `CURRENT_VIDEO_QN`，但那是**上一次 open 之后**才写的值；而 read-ahead 必须在
    /// **open 之前**按目标档算出来（`open_streams` 的 `qn` 参数就是为这件事存在的）。
    /// 「自动」档下用户没有显式 qn，用 `prefs::playback::resolve_request_qn` 解析出的
    /// 请求档作为近似——它与服务端实际降级后的档位可能不同，但 read-ahead 只分
    /// 4K / 非 4K 两档，一档之差就是 32MB 与 16MB，不影响正确性。
    ///
    /// 写入点：画质切换请求（`switch_qn_request` / `StreamFailed` / 策略升降档执行处）
    /// 与首次 open 前的解析结果。读取点：全部 `open_dash_for_qn` / `open_for_qn` 调用。
    video_qn: Arc<AtomicU64>,
    // （原 `switch_qn` 字段已删除：它只有写入点 —— `StreamFailed` / `reset_for_new_bvid`
    //  / `switch_qn_request` —— 全文**没有任何读取点**，既不是状态机的输入也不是
    //  渲染数据。旧注释曾宣称「switch_qn 归 0 = 无待处理切换」，那是**假的**：
    //  没有任何代码读它来判定"有无待处理切换」。真实去重由 `opened_once` 与
    //  Erika 的 state 承担。）
    /// 画质/分P 切换过渡提示（"正在切换画质…"）
    switch_notice: Option<String>,
    /// 分P 切换请求（cid，0 = 无）
    switch_page: u64,
    /// 播放 URL 预探测结果（后台 HEAD，写 Arc；仅诊断参考）
    url_probe: Arc<Mutex<Option<(String, bool)>>>,
    probe_state: ReqState<()>,
    /// 最近一次有效播放位置（ms）：self-heal 进入 Error 时 Erika 已把
    /// media_time 清零，用它作换源续播回退点才是用户真实位置。
    last_good_pos_ms: Arc<AtomicU64>,
    /// URL 有效期（`deadline`，绝对 Unix 毫秒）：B 站 playurl 直链带签名 +
    /// deadline，过期即 403（实测约 2h13m）。
    ///
    /// ⚠️ **当前只有写、没有读**：写入点在 `open-effect`（见那里的注释），
    /// 而"临近过期主动重拉"的判定（`playback::url_ttl::deadline_ms_expiring`）
    /// **尚未接线**——所以过期后仍靠「403 → Error → 自愈链重拉」兜底。
    /// 详见 `src/playback/url_ttl.rs` 模块头的「接线状态」。
    play_url_deadline_ms: Arc<AtomicU64>,
    /// 已为哪个 deadline 值触发过刷新（去重）。同样**尚未被读取**
    /// （见上），先保留字段以承接未来的接线。
    deadline_refresh_token: Arc<AtomicU64>,

    // ── 空降助手（SponsorBlock） ──
    sb_segments: Arc<Mutex<Vec<SegmentItem>>>,
    /// 跳过 Toast（文本 + 时刻，3s 自动消失）
    sb_toast: Option<(String, Instant)>,
    /// "跳过一次"已消费 UUID
    sb_skipped_once: Arc<Mutex<HashSet<String>>>,
    /// 手动跳过按钮当前激活片段（uuid, start, end, 标签）
    sb_manual: Arc<Mutex<Option<(String, f64, f64, String)>>>,

    // ── 播放源策略锚点（阈值/判据全在 src/playback/policy.rs） ──
    recovered_ticks: Arc<AtomicU32>,
    abr_last_downshift_ms: Arc<AtomicU64>,
    stall_ticks: Arc<AtomicU32>,
    stall_last_pos_ms: Arc<AtomicU64>,
    stall_last_reopen_ms: Arc<AtomicU64>,
    starve_ticks: Arc<AtomicU32>,
    healthy_ticks: Arc<AtomicU32>,
    /// **链路吞吐估计**（`policy::LinkThroughput`）：窗口**未满**时采样 `est_bps`
    /// （那时内核在全力读 socket，是真实链路吞吐），窗口满时用它替代被背压钳住
    /// 的 `supply_bps` 去判升档（见 `policy::effective_supply_bps` 与
    /// `policy::LinkThroughput` 的完整因果）。
    ///
    /// **必须是实例字段**：两个播放窗口各走自己的链路，共用一个估计会让一个窗口
    /// 在高速网络上学到的值去放行另一个窗口的升档（用错链路的容量判据）。
    /// `Cell` 足够——只在 UI 线程的 `poll_tick` 里读写（渲染期只读，读的是快照）。
    link_tp: Cell<policy::LinkThroughput>,
    /// 起播缓冲门槛兜底放行时刻（ms；0 = 未拦截）
    start_gate_deadline_ms: Arc<AtomicU64>,
    net_notice_active: Arc<AtomicBool>,
    /// 当前源打开时刻（ms）：缓冲爬坡宽限与双流停滞基准的起点
    source_opened_at_ms: Arc<AtomicU64>,
    /// 轮询去重键 `(playing, shown_pos_ms)`：与上次相同时提前返回，不再重写
    /// `play_state`（避免无变化的重渲染）。
    ///
    /// **实例字段而不是进程级 static**：本项目允许同时开多个播放窗口（见
    /// `open_player_window` 注释——旧版"单播放窗口"约束已随新版 reactor 删除）。
    /// 进程级去重会让两个窗口互相压制：后开的窗口把键置成自己的值，先开的窗口
    /// 每 tick 都判定"与上次相同"直接返回 → 它的 `play_state` 再不被写入
    /// （进度/时间冻住）。`Cell` 足够——`poll_tick` 只在 UI 线程跑。
    poll_last_key: Cell<u64>,
    /// 上一 tick 是否在播（新播放 run 的边沿检测）。
    ///
    /// **必须是实例字段**：进程级 static 下两个播放窗口同时播放时，
    /// `if playing && !PREV.swap(true)` 的第二个窗口恒为 false → 它永远不写
    /// `source_opened_at_ms` → `opened_ms == 0` → `since_open_sec` 恒 0 →
    /// `is_starving` / `is_healthy` / `is_recovered`（都要求过 `RAMP_GRACE_SEC`）
    /// 全部恒 false → `decide` 只剩 `ReopenFrozen`：**换 host / 升降档 /
    /// 「网络较慢」提示对该窗口全部 Hold**（自动策略永久失效）。
    prev_playing: Cell<bool>,
    /// 双流累计下载字节（上一 tick）与「上次增长时刻」：停滞秒的基线。
    ///
    /// **必须是实例字段**（同 [`PlayerWindow::prev_playing`]）：两个窗口的 poll
    /// 在同一 UI 线程交替执行，进程级 static 会让 `swap` 把彼此的基线互相覆盖
    /// → `downloaded_bytes > 上次` 变成**跨窗口比较**，`stalled_sec` 要么每 tick
    /// 被刷新（真死流检不出来）要么算出巨值（无收益换 host、给健康 host 记
    /// 失败分、甚至触发整流重开）。
    last_video_dl: Cell<u64>,
    last_audio_dl: Cell<u64>,
    last_video_growth_ms: Cell<u64>,
    last_audio_growth_ms: Cell<u64>,
    /// 换 host / 重开共用锚点（`since_switch_ms` 冷却基准）与升档独立锚点
    /// （`since_upshift_ms`）。同样必须是实例字段：多窗口共用一个冷却锚点时，
    /// 一个窗口换 host 会把另一个窗口的冷却一起重置（冷却形同虚设）。
    last_source_switch_ms: Cell<u64>,
    last_upshift_ms: Cell<u64>,
    /// 预载期停滞自愈（未点播放时）的三个锚点：字节基线 / 上次增长 / 上次换源。
    /// 同属"多窗口会互相覆盖基线"的量，一并为实例字段。
    last_preload_dl: Cell<u64>,
    last_preload_growth_ms: Cell<u64>,
    last_preload_switch_ms: Cell<u64>,
    /// 「结束」判定的一次性去重标志（见 [`PlayerWindow::poll_tick`] 结尾分支）。
    /// 进程级 static 会让第二个播放窗口的结束横幅被吞。
    ended_marked: Cell<bool>,

    // ── 控制条显隐 / 进度条拖拽：原进程级 static，全部挪进实例字段 ──
    /// 控制条"最后交互"时间戳（单调钟 ms）。
    ///
    /// **必须是实例字段**：进程级 static 下，在 A 窗口移动鼠标会把时间戳
    /// 刷新，B 窗口的 `controls_tick` 读到 `idle < 3s` → B 的控制条
    ///（190 alpha 黑底那一层）**永不自动隐藏**。多窗口是受支持的特性
    ///（见 `open_player_window` 注释），各窗口的控制条显隐必须各自独立。
    controls_last_active_at: Cell<u64>,
    /// 指针活动节流锚点（墙钟 ms）与"控制条当前是否可见"的镜像（`Rc<Cell>`）。
    /// 供指针回调在**不排队消息**的情况下判断是否需要唤醒渲染。
    ///
    /// 为什么必须有这块：`on_pointer_moved` 的回调走 `cx.callback`，**每次事件
    /// 都会排队一条消息**，而 reactor 的组件模型是"有消息 → 必重跑 `view()`
    /// → 整棵树重建"（几百个元素，含右栏列表）。鼠标在视频区/控制条上移动时
    /// 事件频率是每帧数十到数百次——等于把整窗重渲染挂在鼠标上，还与视频渲染
    /// 抢同一个 UI 线程。这里的回调改为**普通闭包**（不排队消息）：
    /// · 节流窗口内（<120ms）什么都不做；
    /// · 控制条已可见（镜像为 true）时只刷新时间戳，不唤醒渲染；
    /// · 需要"从隐藏变可见"时才 `sender.send(ControlsActivity)`。
    controls_ping_at: Rc<Cell<u64>>,
    /// 进度条 hover 的指针节流戳（`Rc<Cell<u64>>`，**与 `controls_ping_at` 分开**）：
    /// 两处节流的目的不同（一个管控制条唤醒、一个管气泡跟随），共用一个戳会让
    /// 鼠标先扫过视频区（刷新控制条戳）再进进度条时，第一次移动就被吞掉。
    slider_hover_ping_at: Rc<Cell<u64>>,
    controls_visible_cell: Rc<Cell<bool>>,
    /// 最近一次 Slider 值变化时间戳（墙钟 ms）。任何 ValueChanged 都刷新——
    /// 含轮询程序刷新（播放中持续刷新抑制 seek）；用户拖拽停止后不再刷新，
    /// 轮询据此检测"松手"再 seek（on_pointer_released 被 Slider 处理，不可依赖）。
    ///
    /// **必须是实例字段**：进程级 static 下，A 窗口拖进度条会把 `value_age`
    /// 压到 <1200ms，B 窗口 tick 据此判定 `dragging=true` → B 的 `shown_pos`
    /// 取 A 拖出来的值（B 的进度条显示错位）。
    ///
    /// `Rc<Cell>` 而不是裸 `Cell`：进度条 `Slider::on_value_changed` 的回调
    /// 是 `'static` 闭包（捕获不了 `&self`），必须共享同一个格子才能读写。
    last_value_at: Rc<Cell<u64>>,
    /// 轮询显示的位置（ms；拖拽期间保持用户拖拽值 + seek 锁定值）。
    /// 同上：进程级 static 会让两个窗口互相覆盖 `shown_pos`。
    last_shown_pos: Rc<Cell<u64>>,
    /// 拖拽活跃：值变化停顿 600ms 且目标偏离播放位置 > 0.8s 时判定为松手，seek 一次。
    /// 同上：进程级 static 下 A 松手后 `swap(false)` 被谁先跑谁消费——
    /// B 窗口的 tick 可能先跑并**对 B 执行 `seek(A 的位置)`**。
    drag_active: Rc<Cell<bool>>,
    /// 最近一次程序更新 Slider 的时间戳（ms）。WinUI 程序设置 Slider.Value 也触发
    /// ValueChanged，且 reconciler 在下一 UI 帧**异步**应用属性——布尔标志会在
    /// set.call 返回后复位、等 on_value_changed 触发时已失效。改用时间戳：
    /// on_value_changed 距最近程序更新 250ms 内的值变化视为程序刷新（忽略），之外
    /// 才是用户真实拖拽。若误判，拖拽判定恒为真，松手后自动 seek 回卡住的显示值 →
    /// 画面反复拉回同一位置（"循环播放"根因）。
    last_prog_update_at: Rc<Cell<u64>>,
    /// 轮询 set position 的目标值（ms）。时间戳判定在 UI 线程繁忙（全屏渲染卡顿）
    /// 时可能失效——reconciler 应用 Slider.Value 延迟 >250ms，on_value_changed 触发
    /// 时距 `last_prog_update_at` 已超 250ms → 轮询刷新被误判为用户拖拽 → 刷新
    /// `last_value_at` → auto-hide 的 dragging 判定恒真 → 控制条播放中永不自动隐藏。
    /// 值匹配免疫延迟：on_value_changed 收到的值与轮询目标一致 → 必为程序刷新。
    last_prog_value: Rc<Cell<u64>>,
    /// 最近一次 seek 的时间戳（ms）与目标（ms）。seek 后 shown_pos 据此锁定显示。
    /// 两个时钟分属不同语义（见 `controls_tick` / `poll_tick` 注释），
    /// 全部与 `last_value_at` 一样必须是实例字段。
    last_seek_at: Cell<u64>,
    last_seek_target: Cell<u64>,
    /// 上一次采样到的内核状态编码（`[perf][KERNEL]` 状态转换打点用）。
    /// 初值 `u8::MAX` = 哨兵：首个采样不打（换视频重置后的首态没有对比意义）。
    /// 实例字段：两个窗口共用一份会把彼此的状态转换吞掉。
    poll_state_code: Cell<u8>,
    /// `[poll]` 心跳日志的节流锚点与上一次打印的状态编码（每 5s 一条，
    /// 状态变化时无条件立即打印）。
    last_poll_log_at: Cell<u64>,
    last_poll_state_code: Cell<u8>,

    // ── 上报 / 落盘节流锚点（原进程级 static）──
    /// 观看进度**服务端**上报锚点（15s 一次）。
    ///
    /// **必须是实例字段**：进程级 static 下同时开两个播放窗口时，15s 内只有
    /// 一个窗口能上报 → **另一个视频在 B 站云历史里的进度缺失**
    ///（这条上报正是"我的页历史永远空"的修复）。
    last_report_at: Cell<u64>,
    /// 进度**本地**心跳落盘锚点（5s 一次）。同上：进程级 static 会让两个窗口
    /// 互相压制对方的落盘（崩溃丢失窗口被拉长到 15s+）。
    last_progress_save_ms: Cell<u64>,

    // ── FPS / 诊断差分基线（原进程级 static）──
    /// 每秒采样用的 9 个差分基线：UI 帧数 / **真正上屏的视频帧** / 合成提交帧 /
    /// 解码帧 / 背压丢帧 / 空闲跳过的渲染 tick / 视频下载字节 / 音频下载字节 /
    /// 上次差分时刻。
    ///
    /// **必须是实例字段**：两个窗口的 `fps_tick` 在同一 UI 线程交替执行，
    /// 进程级 static 会让 `swap` 互相偷走基线 → 后跑的窗口显示"视频 0 fps"、
    /// 网络速度 "0.00 MB/s"（差分恒 0）。
    fps_last_frames: Cell<u64>,
    /// 上屏视频帧基线（`PresenterStats::presented_video_frames`）。
    fps_last_presented: Cell<u64>,
    /// 合成提交帧基线（`PresenterStats::rendered_video_frames`，含没换帧的重复
    /// present）。与 `fps_last_presented` 分开：混用会把合成帧率当成视频帧率。
    fps_last_rendered: Cell<u64>,
    fps_last_decoded: Cell<u64>,
    fps_last_drops: Cell<u64>,
    fps_last_skipped: Cell<u64>,
    fps_last_dl_v: Cell<u64>,
    fps_last_dl_a: Cell<u64>,
    fps_last_dl_at: Cell<u64>,
    /// HTTP Range 请求数基线（`StreamDiag::http_requests`，Erika 进程级单调
    /// 计数）。与 `fps_last_dl_*` **同一处、同一 `dt_s`** 结算——请求速率
    /// （次/秒）就是这样差分出来的，不能另立窗口口径（见 `StreamDiag::
    /// http_req_per_s` 的注释）。同样必须是实例字段：进程级 static 会让两个
    /// 窗口的 `fps_tick` 互相偷基线。
    fps_last_req_v: Cell<u64>,
    fps_last_req_a: Cell<u64>,
    /// UI 帧计数（渲染观察回调每帧 +1）与最近一帧 `Player::tick()` 耗时（微秒）。
    ///
    /// 渲染回调是 `Fn` 闭包、拿不到 `&mut self`，故用 `Rc<Cell>` 承载；
    /// 仍必须**每窗口一份**：进程级 static 下两个窗口的帧计数会合流，
    /// FPS 面板互相污染（显示的是"两个窗口加起来"的帧率）。
    ui_frames: Rc<Cell<u64>>,
    tick_us: Rc<Cell<u64>>,

    // ── open 收尾 / 窗口生命周期 ──
    /// open 前 `pause_rendering()` 之后**待补的 resume**。
    ///
    /// `open_settled`（100ms 收尾）里唯一配对的 `resume_rendering()` 在
    /// `try_borrow_mut` 冲突时会被跳过，而 `poll_tick` 在 Ready/Playing 下
    /// **没有任何 resume**——一旦跳过就是**画面永久冻结**。用一个实例标志把
    /// "欠下的 resume"记下来，由 `poll_tick` 在下次成功借用时补做。
    /// 同一标志也覆盖 `arm_one_shot(OpenSettled)` 注册失败（定时器创建失败 →
    /// `open_settled` 根本不执行）的情况。
    pending_render_resume: Cell<bool>,
    /// "已有在飞的 open"守卫。
    ///
    /// `open_dash` 是**异步**的：提交成功后要过一会儿内核才把 state 变成
    /// `Opening`，而 `maybe_open` 原有的"防重复 open"守卫**只判 `Opening`**。
    /// 在这个窗口期里，open-effect 的重开路径与 poll 的自愈换源分支可能各提交
    /// 一次 `open_dash` → 两个 bg_open 线程同时在飞 → **teardown 与在飞线程
    /// 竞态**（已记录的 0xc0000005 诱因）。用一个实例标志把"已提交、尚未收尾"
    /// 这段窗口封住：置位 = open 提交成功且收尾还没跑。
    /// 兜底清位在 `poll_tick`（内核已给出终态）与 `reset_for_new_bvid`。
    open_in_flight: Cell<bool>,
    /// **正在后台准备候选链的键**（`"video#audio"`；`None` = 没有在准备）。
    ///
    /// 候选链的构建（`playback::prepare_candidates`）含**并行网络测速**，实测
    /// 667ms，只能在后台线程做——这是"方案 B：把 open 的前置整段挪出 UI 线程"
    /// 的记账位。它解决两件事：
    /// 1. **去重**：`maybe_open` 挂在 500ms poll 上，会反复走到"候选还没备好"
    ///    的分支；没有这个键，一次开播就能起 N 个后台任务、重复测速抢带宽。
    /// 2. **等待上限**：值是 `(键, 起跑毫秒)`。任务被取消（窗口退休）时完成消息
    ///    永远不会回来，键就会一直占着——所以超过 [`PREPARE_MAX_WAIT_MS`] 视为
    ///    失效，`maybe_open` 转用不测速的名单顺序开播（绝不把"能播"变成
    ///    "播不了"）。
    prep_inflight: Rc<RefCell<Option<(String, u64)>>>,
    /// **从"候选链还没备好"到现在的等待起点**（毫秒墙钟；0 = 不在等）。
    ///
    /// 与 `prep_inflight` 里的起跑时刻分工不同：那个记的是**单条任务**的起跑时间，
    /// 而这个记的是"这次开播请求从什么时候开始等候选"。两者必须分开算——
    /// 若只看单条任务，`maybe_open` 可能在"准备完成但缓存键对不上"时反复起新任务，
    /// 每条都"刚开始不久"、永远到不了上限，open 就卡在"缓冲中"下不去了。
    /// 到 [`PREPARE_MAX_WAIT_MS`] 一律改用不测速的名单顺序开播。
    prep_wait_since: Cell<u64>,
    /// 上一次 open 尝试的**失败原因**（渲染期直接展示给用户 + 提供"重试"）。
    ///
    /// 为什么单独存一份：`maybe_open` 里有三条失败路径**只写诊断日志**
    /// （`Player` 未创建 / 详情里没有 DASH 视频流 / 没有 DASH 音频流）。其中
    /// "详情成功但没有流地址"这一条 `detail.play_error` 是 `None`，于是
    /// `show_play_error` 判定不成立 → 用户只看到黑屏封面，**没有任何解释**，
    /// 只能去翻日志（同 live.rs 里 `open_error` 要解决的问题）。
    open_error: Option<String>,
    // （曾计划加一个"窗口关闭标志（Drop 置位）"给风控复检线程做取消用，
    //  最终改用 reactor 的**作用域取消**：`cx.spawn_background` 的
    //  `CancellationToken` + `sleep_or_cancelled` 分段睡眠，窗口退休时 token
    //  自动置位。再维护一份自己的标志只会多出一个"只写不读"的死字段。）

    // ── 下拉/菜单回调缓存（帧间 identity 必须稳定）──
    /// 画质菜单项快照 `(qn, 描述, 是否可用)`：菜单回调**不捕获快照**，
    /// 而是每帧写进这个共享槽、回调读它反查 qn。
    quality_menu_state: Rc<RefCell<Vec<(u64, String, bool)>>>,
    /// 画质菜单回调。**必须在 `create` 里构造一次并缓存**：
    ///
    /// `Menu` 的相等性依赖回调相等，而捕获型闭包的 `Callback` identity 恒为
    /// `None`，只能靠 `Rc::ptr_eq`——每帧新建闭包必然不等 →
    /// `planner/view.rs` 的 `ViewKind::Menu` 分支无相等短路（440-481）→
    /// `engine` 无条件 `revision += 1` → 原生侧 `SetFlyout(None)` 后**重建
    /// MenuFlyout**（`native/winui/mod.rs` 的 `Command::SetOwnedMenu` 分支，
    /// 3229-3245 行先解绑、3260 起重建）→ 菜单每次重渲染自己关掉，
    /// 且 `core/pump/native_work.rs:360-362` 对 revision 不匹配的点击**静默丢弃**
    ///（无诊断）→ 用户"点了没反应"。播放页每 500ms 轮询重渲染，必然踩中。
    /// 缓存同一个 `Rc`（clone 出来的）→ `ptr_eq` 成立 → 帧间相等 → 不再重建。
    quality_pick_cb: Callback<Key>,
    /// 编码菜单回调。**不需要快照槽**：`Codec::ALL` 是编译期固定三项、label
    /// 唯一，回调自己反查即可（同 `quality_pick_cb` 之所以要槽，是因为 qn 表由
    /// B 站按视频下发、每帧不同）。
    ///
    /// 同样必须缓存成实例字段：菜单回调每帧重建会让 reactor 认定控件变了而重建
    /// flyout，配合播放页 500ms 轮询重渲染 → 点击被静默丢弃（理由见
    /// [`PlayerWindow::quality_pick_cb`]）。
    codec_pick_cb: Callback<Key>,
    /// 字幕（CC）菜单项快照 = **有序 label 表**，下标即 `SubtitleSelect` 的索引
    /// 语义（`0` = 关闭字幕，`1..=` 轨道第 `idx-1` 项）。与
    /// [`PlayerWindow::quality_menu_state`] 同款：菜单回调不捕获快照，而是每帧
    /// 写进这个共享槽、回调读它反查索引。
    subtitle_menu_state: Rc<RefCell<Vec<String>>>,
    /// 字幕（CC）菜单回调，同款缓存（理由见 `quality_pick_cb`）。
    ///
    /// ⚠️ 迁移：本版 `Menu` 回调派发的**是菜单项的 key**（旧版派发 label），
    /// subtitle 菜单的 key 形如 `sub{i}` —— 下游按下标反查，不再依赖 label 唯一化。
    subtitle_pick_cb: Callback<Key>,
    /// 字幕预设色块（`Border::on_tapped`）回调，顺序同 `SUBTITLE_COLOR_PRESETS`。
    /// 每个色块必须捕获自己的色值 → 闭包天然是捕获型 → 只能靠实例字段缓存
    /// 拿稳定 identity（理由同 `quality_pick_cb`）。
    subtitle_color_cbs: Vec<Callback<()>>,

    // ── 弹幕时间线 ──
    danmaku: Arc<Mutex<Option<DanmakuTimeline>>>,
    danmaku_state: ReqState<()>,
    /// **合并前**的原始弹幕条目（后台拉取后写入）。
    ///
    /// 唯一用途：合并设置变化时重新合并（[`PlayerWindow::refeed_danmaku`]）。
    /// 合并是有损的（重复条目被并成一条），结果反推不回原始序列，不保留就
    /// 只能等下次打开视频才生效——而那正是用户抱怨的"看不到效果"。
    ///
    /// **内层是 `Arc<Vec<Danmaku>>` 而不是 `Vec`**：外层 Arc 只护住了 Mutex，
    /// 载荷本身在 `refeed_danmaku` 里仍是一次**全量深拷贝**——热门视频 10 万条
    /// × 每条 3 个 String ≈ 20MB，每次改合并设置都在 UI 线程上拷一遍（随后
    /// `danmaku_build` 又产出一份新时间线，峰值 3× raw）。内层挂 Arc 后交接是
    /// 引用计数递增，O(1) 且零瞬时拷贝。`Vec` 本身是 `Send + Sync`，不损失可发送性。
    ///
    /// 切视频时必须清（`reset_for_new_bvid`）：否则上一个视频的 raw 整份常驻到
    /// 新弹幕到达为止，与新拉取结果短暂并存（两份 raw 同时在内存里）。
    danmaku_raw: Arc<Mutex<Option<Arc<Vec<Danmaku>>>>>,
    /// 最近一次拉取/重新合并的真实统计（诊断浮窗那一行的唯一数据源）。
    ///
    /// **Arc 槽**：合并跑在后台线程，统计随弹幕一起写回（与 `danmaku` 同款）；
    /// UI 线程在 `DanmakuDone` 里搬到 `danmaku_merge_stats` 供渲染期读。
    danmaku_merge_slot: Arc<Mutex<Option<DanmakuMergeStats>>>,
    danmaku_merge_stats: Option<DanmakuMergeStats>,
    /// 已应用的合并设置版本号（`prefs::danmaku::merge_rev` 的快照）：
    /// 轮询里比对不一致 = 用户在设置页改了弹幕合并 → 用内存里的原始弹幕重算。
    danmaku_merge_rev: Rc<Cell<u64>>,
    /// 已应用的**屏蔽规则**版本号（`prefs::danmaku::block_words_rev` 的快照）。
    ///
    /// 与 `danmaku_merge_rev` 同款、同一触发面（设置页）：合并设置改的是"哪些
    /// 弹幕被并成一条"，屏蔽规则改的是"哪些弹幕根本不上屏"——两者都在设置页的
    /// 弹幕卡片里，都必须改完立刻生效。
    ///
    /// 与合并那条的**结构性差别**：合并参数不在 `DanmakuStyle` 里，所以 `poll_tick`
    /// 每次都是拿 `danmaku_style_ref` 里那份**创建窗口时的快照**去应用；而规则
    /// （`block_words`）是 `DanmakuStyle` 的字段，播放窗口自己没有任何一处重读磁盘，
    /// 于是设置页写下的新规则永远进不来。这个版本号就是那条缺失的通道：比对到
    /// 变化 → 重读磁盘 → 同时刷新 `danmaku_style_ref`（内核用的那份）、
    /// `danmaku_style`（诊断浮窗「屏蔽规则」那行的读点，见 `diag_body`）与
    /// 传给面板的渲染期快照。
    danmaku_rule_rev: Rc<Cell<u64>>,

    // ── 全屏 / 结束 / 已播 ──
    fullscreen: bool,
    /// 「铺满窗口」：**收起右侧信息栏/简介，但窗口本身仍是普通窗口**
    /// （不无边框、不铺显示器）。
    ///
    /// 为什么与 [`Self::fullscreen`] 分开而不是合用一个标志：那一个 bool 此前
    /// 同时驱动**两件独立的事**——
    /// ① Win32 去边框、铺满显示器（`apply_window_fullscreen`）；
    /// ② 窗口内布局收起侧栏与简介（`render_body` 的 `outer_cols`/`inner_rows`）。
    /// 这两件事在产品上是**不同的姿态**：BiliDesk 就把它们拆成「铺满窗口」
    /// （收侧栏，仍是窗口）与「全屏」（F / 双击）两个入口。
    ///
    /// 合并的代价是**中间档缺失**——用户想要"一边看视频一边瞄评论"时只能被迫
    /// 全屏，而全屏下鼠标不在窗口上时连控制条都难以唤出。
    ///
    /// 四个状态的对应关系：
    ///
    /// | 状态 | 窗口 | 侧栏/简介 |
    /// |---|---|---|
    /// | 普通 | 普通有边框窗口（带标题栏） | 展开 |
    /// | **铺满**（`panel_collapsed = true`） | 普通有边框窗口（带标题栏） | **收起** |
    /// | 全屏（`fullscreen = true`） | 无边框铺满显示器 | 收起 |
    /// | 全屏 + 铺满（两者都为 true） | 无边框铺满显示器 | 收起 |
    ///
    /// 布局侧一律读 [`Self::panel_is_hidden`]（= `fullscreen || panel_collapsed`），
    /// Win32 窗口样式只读 `fullscreen`。**任何新的布局分支都必须用前者**，
    /// 否则会出现"全屏了但侧栏还在"或"铺满了却顺带把窗口也变无边框"。
    panel_collapsed: bool,
    /// 本播放窗的 HWND（`create` 里经 `run_window` 写入；0 = 尚未取得）。
    ///
    /// 真全屏（无边框、铺满显示器）没有库级 API，只能在本窗口上直接调 Win32。
    /// 句柄按**窗口**存，而不是复用全局 `PLAYER_HWND`：后者是"最后打开的那个
    /// 播放窗"，多开时点 A 窗的全屏会改到 B 窗。
    hwnd: Rc<Cell<isize>>,
    /// 进入真全屏前的窗口样式与外框；`None` = 当前不是 Win32 全屏。
    fullscreen_saved: RefCell<Option<SavedWindowFrame>>,
    ended: bool,
    /// 视频是否已开始播放过（任一时刻 playing=true）：暂停时 overlay 需保留
    /// 视频最后一帧而不是显示封面——封面只在**从未播放**时显示。
    ever_played: bool,
    ever_played_ref: Arc<AtomicBool>,

    // ── FPS 面板 / 诊断浮窗 ──
    fps_text: String,
    diag_open: bool,
    diag_net: NetworkDiag,
    /// 内核性能统计快照（每秒一次；仅在诊断浮层开着时更新，见 `PlayerMsg::Fps`）
    diag_stats: DiagSnapshot,

    // ── 恢复进度 / open 状态 ──
    /// 恢复播放进度（秒；open 完成后 seek）
    resume_pos: Rc<Cell<f64>>,
    /// 当前媒体已 open 过（true → 点播放直接 play，不从新 open 从头播）
    opened_once: Rc<Cell<bool>>,
    /// 画质/分P 切换前的播放状态（Some(是否在播放)）：重开完成时按它决定
    /// play/保持暂停，配合 resume_pos seek 回原位置。用一次即清。
    switch_playing: Rc<Cell<Option<bool>>>,
    /// **本次续播会话**是否已经把 seek 交给过内核。
    ///
    /// 判据由 [`resume_seek_action`]（纯函数，单测锁定）给出：同一次续播里为
    /// **同一个目标位**重复发 seek 不是"去重"，是**再排一次队**——Erika 的
    /// playback worker 顺序消费命令（`begin_playback_command_execution` 只丢掉
    /// **比已执行序号更旧**的命令），于是第二个 seek 会在第一个的预滚跑完之后
    /// 再从头做一遍（flush 解码器 → 定位关键帧 → 丢帧追帧），而它要的目标位
    /// 与第一个**完全相同**——纯白付。
    ///
    /// 置位点：`issue_resume_seek`；清除点：每一次"新续播会话"的起点
    /// （`resume_after_heal` 被置 true 的三处），语义是"新的一条流，之前那次
    /// seek 已经作废"。
    resume_seek_sent: Rc<Cell<bool>>,

    // ── 控制栏显隐（PiliPlus 桌面端逻辑） ──
    /// 初始隐藏；鼠标进入/移动 → 显示 + 刷新交互时间戳；静止 3s → 自动隐藏；
    /// 移出 → 短延迟确认后隐藏；拖进度条中不自动隐藏。
    controls_visible: bool,

    // ── 字幕 ──
    subtitle_tracks: Arc<Mutex<Vec<SubtitleTrackModel>>>,
    /// 当前选中索引（0=关闭字幕，1..= 轨道列表第 idx-1 项）
    subtitle_idx: Rc<Cell<usize>>,
    /// 后台下载完成待应用（track_id, vtt_path）
    pending_subtitle: Arc<Mutex<Option<(u64, String)>>>,
    /// 最近一次成功加载到内核的外部字幕轨 id；轮询发现内核选中项丢失时用它重选。
    subtitle_track_id: Cell<Option<i64>>,
    subtitle_style: SubtitleStyle,
    style_open: bool,
    /// 字幕面板内"自定义颜色"子视图开关
    color_picker_open: bool,

    // ── 弹幕样式 ──
    danmaku_style: DanmakuStyle,
    /// 实时值（500ms 轮询重设兜底：自愈重建后 presenter 用默认 config）
    danmaku_style_ref: Rc<RefCell<DanmakuStyle>>,
    danmaku_style_open: bool,

    // ── 评论区（M4 楼中楼） ──
    /// 主评论列表。**内层是 `Arc<Vec<_>>`**：写侧整体替换（后台线程构造新表），
    /// 渲染侧只 clone 一次 Arc——旧实现每次渲染都深拷贝整个 Vec（上限
    /// `COMMENTS_CAP`=300 条、每条 4 个 String），而播放中每 500ms 就重渲染一次。
    comments: Arc<Mutex<Arc<Vec<CommentItem>>>>,
    /// 评论游标（游标式分页）：next_offset + 是否到底 + 拉取触发序号
    comment_cursor: Arc<Mutex<Option<String>>>,
    comment_is_end: Arc<AtomicBool>,
    comment_fetch_seq: u64,
    /// 评论请求**代际**：每次发请求 +1，响应回来比一次，不一致即丢弃。
    /// 旧实现只比 bvid——切排序后旧排序那一页仍满足"bvid 相同"，会被当成
    /// 合法追加塞进新列表（重复 rpid → keyed key 重复 → 声明期拒绝整棵声明
    /// 并 shutdown 该窗口 pump；运行期 `exit_ui_thread()` 直接退出 UI 线程）。
    comments_gen: Arc<AtomicU64>,
    /// 评论排序：0=热度（默认，like）｜1=时间（官方时序）
    comment_sort: u32,
    comment_total: Arc<Mutex<u64>>,
    comment_error: Arc<Mutex<Option<String>>>,
    comment_state: ReqState<()>,
    /// 楼中楼下钻视图：Some(root) = 正在查看该楼回复
    thread_root: Option<CommentItem>,
    /// 楼中楼回复列表（内层同样 `Arc<Vec<_>>`，理由见 `comments`）
    thread_replies: Arc<Mutex<Arc<Vec<CommentItem>>>>,
    thread_loaded_pages: Arc<AtomicU32>,
    thread_total: Arc<Mutex<u64>>,
    thread_is_end: Arc<AtomicBool>,
    thread_fetch_seq: u64,
    thread_state: ReqState<()>,
    /// 楼中楼请求代际（换楼后旧的在飞响应必须整条丢弃，否则回复会串台）
    thread_gen: Arc<AtomicU64>,
    /// 右侧 tab：0=相关视频，1=评论，2=播放列表，3=合集
    active_tab: u32,

    // ── 稍后再看 ──
    toview_req: u32,
    toview_state: ReqState<()>,

    // ── 互动状态（点赞/投币/收藏） ──
    has_like: bool,
    has_coin: bool,
    has_fav: bool,
    rel_state: ReqState<()>,
    /// 分享操作结果反馈文字（分享面板本身是挂在按钮上的原生 `Flyout`，
    /// 开关状态不进宿主 state —— `Flyout` 没有 IsOpen 读数/事件）
    share_feedback: Option<String>,
    /// 操作栏账号动作（点赞/投币）请求 + 状态
    action_req: Option<(PlayAction, u32)>,
    action_state: ReqState<PlayAction>,

    // ── 关注 UP 主 ──
    followed: bool,
    /// 处于拉黑态（与 `followed` 互斥，来自 `/x/relation` 的 attribute 4/5/128）。
    ///
    /// 必须单独记：拉黑不是"未关注"，按钮若显示成「＋ 关注」，用户一点就得到
    /// 服务端拒绝（拉黑中无法关注），看起来像功能坏了。
    follow_blocked: bool,
    follow_query_state: ReqState<()>,
    follow_action_req: u32,
    follow_state: ReqState<()>,

    // ── 弹幕发送 ──
    /// 弹幕输入框的**真源**（受控）。`on_text_changed` 同步写它、`danmaku_input_panel`
    /// 渲染时把它作为 `.text(..)` 声明出去 —— 声明值与原生值一致，reconciler 无事
    /// 可做，既不丢输入也不会"推空串 → 循环"（实测症状与诊断见该字段的历史注释
    /// 与 `danmaku_input_panel` 里 `.text(..)` 那段）。
    ///
    /// 存 `Arc<Mutex<String>>` 而不是普通字段：值要在 `update`（`DanmakuTyped`）与
    /// 渲染两处读写，而渲染期持有 `&self`。
    danmaku_input: Arc<Mutex<String>>,
    danmaku_send_state: ReqState<()>,
    danmaku_input_open: bool,
    /// 弹窗与播放联动：打开时暂停并记录原状态，关闭时若原先在播则恢复
    danmaku_was_playing: Rc<Cell<bool>>,

    // ── 评论 / 回复发送 ──
    comment_input: Arc<Mutex<String>>,
    reply_input: Arc<Mutex<String>>,
    /// 本次会话里被本地改过点赞状态的评论：`rpid -> (是否已赞, 展示用计数)`。
    ///
    /// **为什么需要它**：接口的 `action` 字段是"打开页面那一刻"的状态，用户点完
    /// 点赞后不重拉列表，那个字段不会变——没有这层覆盖，按钮既不会亮也不会灭。
    /// 请求失败时 `toggle_comment_like` 会把旧值写回来（回滚）。
    comment_like_overrides: HashMap<i64, (bool, i64)>,
    /// 点赞请求发出**之前**的 `(是否已赞, 计数)`，只用于失败回滚。
    ///
    /// 为什么要单独存：成功后 `comment_like_overrides` 里的值就是新的期望值，
    /// 没有别处能拿到"点之前长什么样"。请求回来时按 rpid 取走并清掉。
    comment_like_rollback: HashMap<i64, (bool, i64)>,
    /// 正在飞行的点赞请求：`rpid` 集合。用于 ① 按钮禁点（防连点打乱顺序）、
    /// ② 响应回来时判断这条是不是最新一次请求的。
    comment_like_inflight: HashSet<i64>,
    /// 已被用户点开「查看更多」的评论 rpid 集合。
    ///
    /// 官方客户端把长评论截断到 4 行 +「查看更多」文字链，默认折叠——否则一条
    /// 长评论会把整片列表往下推，扫读时找不到下一条。
    expanded_comments: HashSet<i64>,
    /// 记录当前展开回复框的 (root 一级 rpid, parent 二级 rpid, 被回复用户名)
    reply_target: Option<(i64, i64, String)>,
    /// 待发送评论：(内容, root, parent, 被回复用户名)
    pending_comment: Arc<Mutex<Option<(String, i64, i64, String)>>>,
    comment_send_req: u32,
    comment_send_state: ReqState<()>,
    /// 发送成功的 rpid + 内容 + root（后台风控检测线程读取）
    sent_rpid: Arc<Mutex<Option<(u64, String, i64)>>>,

    // ── 收藏到收藏夹 ──
    // ⚠️ 原来这里有 `fav_open: bool`（面板开关）与独立的
    // `popup_anchor_x: Rc<Cell<(f64, f64)>>`（按字符宽度**估算**的按钮 x 锚点）。
    // 两者都随收藏面板改用原生 `Flyout` 而删除：`Flyout` 由框架按**真实控件
    // 几何**定位并自带 light-dismiss，既不需要"开/关"状态，也不需要估算锚点。
    fav_folders: Arc<Mutex<Vec<FavFolderModel>>>,
/// 收藏浮窗内容的**记忆化**结果：`(收藏夹表版本, 加载态/错误态版本, 内容)`。
    ///
    /// 理由：这两个 `Flyout` 的内容是**每次渲染都构造**的（`Flyout::rich(内容)` 需要
    /// 立即拿到 `View`），而 `Flyout` 默认是关闭的 —— 于是收藏/分享面板一秒钟
    /// 白建几十个 `Button` + 上百个 `String`（N 个收藏夹各 1 个 Button + 1 个
    /// format!），5 拍/秒（500ms 轮询×2 + 1s FPS + 1s SetDiagNet + 1s ControlsTick）。
    /// 收藏夹 30 个时就是 ~150 个 Button/秒的纯浪费。
    ///
    /// 判据用**版本号**而不是逐字段比值：`fav_folders` 只由 `load_fav_folders`
    /// 整体替换、`fav_state` 只在加载态/错误态之间迁移、`share_feedback` 只在
    /// 分享动作后变化。三者任一变了才重建。
    /// `(缓存键, 内容)`；`None` = 还没建过。
    fav_popup_cache: Rc<RefCell<Option<(FavPopupKey, View)>>>,
    /// 分享浮窗内容的记忆化（同上；键只有 `share_feedback` 一个字段，它一变
    /// 内容就变）。做成 `Rc<RefCell<..>>` 是为了在 `&self` 的渲染函数里写。
    share_popup_cache: Rc<RefCell<Option<SharePopupCache>>>,
    /// 相关视频列表的记忆化（见 [`RelatedCacheKey`]）。
    ///
    /// 为什么值得（2026-10-25 性能专项）：`related_list` 每次整窗重建都会跑，
    /// 而播放稳态是 3 次重建/秒。它每次要建 20~40 张卡：每张卡 ≥6 次 `String`
    /// 分配（bvid/cover/title 各一次、tooltip 一次、两处 format!），外加
    /// **每张卡两个 `cx.message`/`cx.callback` 闭包**（`Callback::new` 会分配
    /// `Rc` 并把闭包装箱）。合计每秒上千次分配 + 几十次闭包构造，而这份列表
    /// 在两次重建之间**几乎从不变化**（related 只在详情刷新时整体替换）。
    ///
    /// 命中时 `View::clone()` 只复制 `Rc`（O(1)），整个子树直接复用。
    related_cache: Rc<RefCell<Option<(RelatedCacheKey, View)>>>,
    /// 收藏浮窗缓存键的两个分量：收藏夹表版本 + 加载/错误态版本。
    /// 用 `AtomicU64`：收藏夹表是在**后台线程**里写的（`load_fav_folders` 的
    /// 闭包写 `fav_folders` 槽），版本号必须能从那一侧推进。两个都只增不减，
    /// `Relaxed` 足够（它只用于"变没变"的判据，不承担任何同步语义）。
    fav_folders_rev: Arc<AtomicU64>,
    fav_state_rev: Arc<AtomicU64>,
    /// 发布时间的**显示文本**记忆化：`(unix 秒, 格式化结果)`。
    ///
    /// `fmt_pubdate` 每次调用都要 `TimeZone::system()` + 一次时区换算 + 格式化，
    /// 而它是详情区每帧渲染的一部分（详情区每秒至少 5 拍），值却是整支视频的
    /// 常量。缓存一项即可（同一时刻只显示一支视频的发布时间）。
    /// `Cell<Option<(i64, Rc<str>)>>`：UI 线程单线程读写，`&self` 里可写。
    pubdate_text: Cell<Option<(i64, std::rc::Rc<str>)>>,
    // ⚠️ 原来这里还有 `fav_load_req: u32`（面板"打开次数"版本号，用于在打开
    // 时重拉收藏夹）。`Flyout` 没有打开事件可挂，预拉改成详情就绪时做一次，
    // 版本号不再需要。
    fav_state: ReqState<()>,
    /// 待加入收藏夹：(aid, media_id)
    fav_add_req: Option<(u64, u64)>,
    fav_add_state: ReqState<()>,
    /// **本视频当前被收藏在哪些收藏夹里**（media_id 集合）。
    ///
    /// 为什么需要：取消收藏的接口必须传"从哪个收藏夹移除"，而 relation 查询只给
    /// `has_fav` 这个布尔值、不给位置。空集有两种含义，**必须靠 `fav_probe_state`
    /// 区分**：
    /// - 查完了，确实一个夹都没有（不该发生，`has_fav` 刚说是 true）；
    /// - 还没查完 / 查失败（`fav_probe_state` 非 Success）→ 此时点收藏按钮
    ///   **退回打开收藏夹面板**，让用户自己选要移除哪个，而不是"点了没反应"。
    fav_in_folders: Arc<Mutex<HashSet<u64>>>,
    /// 反查进度（用于按钮文案与是否退回面板的判据）
    fav_probe_state: ReqState<()>,
    /// 取消收藏的请求状态
    fav_remove_state: ReqState<()>,
    /// **正在全屏查看的图片 URL**（`None` = 未打开）。
    ///
    /// 独立的一层浮在**整个窗口**之上（不是评论区里）—— 用户点评论附图后要看清
    /// 细节，让它在右栏 440 DIP 里放大是没有意义的。
    image_viewer: Option<String>,
    /// 「已保存到 …」的一行提示（`None` = 不显示）。
    ///
    /// 放在字段上而不是消息载荷里：提示要**留在屏幕上**给用户看清路径，而
    /// `ImageSaved` 一到就被消费的写法会让它闪一下就没了。查看器关闭时清空
    /// （`CloseImage` 分支），否则下次打开会看到上次的路径。
    image_saved_hint: Option<String>,

    // ── 弹幕输入 ──
    /// 「发送弹幕」的稳定回调，**构造一次、每帧 clone**。
    ///
    /// ⚠️ **为什么不能用 `cx.message(PlayerMsg::SendDanmaku)` 现场造**
    /// （用户 2026-09-29 反馈"发弹幕连字都输入不进去、也点不了发送"，视频页与
    /// 直播页同时中招）：
    ///
    /// `ComponentContext::message` 的实现是 `self.callback(move |()| msg.clone())`
    /// ——那个闭包**捕获了 `msg`**，于是 `size_of::<F>() != 0`，走
    /// `LocalSender::callback` 的**捕获分支**（`core/component/mod.rs` 1029-1042），
    /// 拿不到稳定 identity；`Callback` 的相等性退化成 `Rc::ptr_eq`
    /// （`element.rs` 2595-2604）→ **每帧都是一个新的 Rc，永远判不等**。
    ///
    /// 这个不等要付的代价不是"多比一次"，而是**原生侧被反复重做**：属性无相等
    /// 短路 → 引擎无条件 `revision += 1` → `native/winui/mod.rs` 的
    /// `set_key_accelerators` 每帧 `KeyboardAccelerators().Clear()` 再逐条重挂。
    /// 播放中每 500ms 必有一次轮询重渲染（`poll_tick`），于是这个**输入面板自己的
    /// 键盘加速器在面板打开的整个期间每 0.5s 被拆一次重装一次**。本文件
    /// `quality_combo` 的字段注释记录过同一机制在 `Menu` 上的后果（菜单刚弹出就被
    /// 自己关掉 + revision 不匹配的点击被 `native_work.rs` 静默丢弃 → "点了没反应"）。
    ///
    /// 这里改成**无捕获**闭包（`|| PlayerMsg::SendDanmaku`，不捕获任何东西）：
    /// `size_of::<F>() == 0` → 命中 `LocalSender::callback` 的**稳定 identity 分支**
    /// → 帧间判等 → 不再 `Clear()` + 重挂。即便如此仍然存成字段、每帧 clone，
    /// 与 `quality_pick_cb` / `subtitle_pick_cb` 保持同一套写法：稳定 identity 是
    /// **构造方式**带来的性质，缓存只是把"必须这样构造"变成写代码时就看得见的约束。
    danmaku_send_cb: Callback<()>,
    /// 「已发弹幕输入」的**诊断去重**标记：`DanmakuTyped` 每次到达都记一条日志太吵
    /// （打字期间每帧都可能来），只在"内容长度真的变了"时记。
    danmaku_typed_last_log: (usize, u64),

    // ── 进度条 / 封面交互 ──
    /// 拖拽进度条时的 tooltip 显示位置（ms）
    drag_tip_ms: u32,
    /// 进度条实测宽度（DIP）：`Slider::on_size_changed` 回调写入。
    /// 自绘拖拽 tooltip 要跟随 thumb 定位（`value/max × 宽度`）、缓存条长度也要按
    /// 实际宽度换算，因此必须知道真实宽度（首帧回调到达前用 `SLIDER_W_EST` 兜底）。
    slider_width: Rc<Cell<f64>>,
    cover_hover: bool,
    /// 指针停在进度条上（`SetSliderHover` 落状态）：hover（未拖拽）时也显示
    /// 时间 tooltip。
    slider_hover: bool,
    /// 指针在进度条上的局部 x（DIP，`SetSliderHoverPos` 落状态）。hover 时
    /// 气泡时间点 = `x / slider_w × duration`（"鼠标放哪指哪"）；`None` = 未悬停。
    slider_hover_pos: Option<f64>,

    // ── 进度条画面预览（videoshot 雪碧图，任务 ②） ──
    /// 雪碧图计划（详情就绪后后台拉取；`None` = 无预览/失败，气泡降级纯时间）。
    /// 用 `Arc` 而非 `Rc`：消息与后台解码任务都要求 `Send`，`Arc::clone`
    /// 让后台线程与渲染期共享同一份计划（零拷贝）；单窗口生命周期内
    /// UI 线程是唯一写者，渲染期 `.as_ref()` 只读。
    sprite_plan: Option<Arc<SpritePlan>>,
    /// 单帧 PNG 缓存（LRU 128 帧，键 `(page, frame)`）。UI 线程读写——后台线程
    /// 解码完经 `SpriteFramesReady` 消息回投，由 update 落缓存。
    sprite_frames: Rc<RefCell<SpriteFrameCache>>,
    /// 雪碧图页字节缓存（上限 [`SPRITE_PAGE_CACHE_CAP`] 页）：同页跨格拖动
    /// 不重复下载（拖动来回扫时最常见的命中形态）。
    sprite_pages: Arc<Mutex<Vec<(usize, Arc<[u8]>)>>>,
    /// 后台解码单槽位去重：`true` = 已有一次解码在飞，新目标只更新时间、不
    /// 再发请求；帧回来（或失败）时复位。
    sprite_decode_busy: bool,
    /// 最近一次后台解码的开始时刻（wall ms，仅 `sprite_decode_busy` 期间有效）：
    /// 帧到达时结算解码耗时进 `[viewpoint]` 日志。
    sprite_decode_started_at: Option<u64>,
    /// 最近一次目标格 `(page, frame)`：拖动快速扫过时**目标格变化才动作**
    /// （同一格的重复拖动不重新解码/不重复发起请求）。
    sprite_target_frame: Option<(usize, usize)>,
    /// 相关视频列表里**指针停留的那张卡的 bvid**（`None` = 没有）。
    ///
    /// 用 **bvid** 而不是列表下标：这份列表会随详情刷新整体重建，用下标做 key
    /// 会出现"指针在 A 上、高亮跑到隔壁"（仓库里同类事故记录见
    /// `ui/private_tabs.rs:23-36`）。bvid 在数据侧已去重（见 `related_list`），
    /// 所以它天然是这张列表里稳定且唯一的身份。
    /// 写侧：卡片的 `on_pointer_entered/exited` → `SetRelatedHover`；读侧：
    /// `related_list` 逐卡用 `card_hovered` 判定 → `.hover_lift(hovered)`。
    related_hover: Option<String>,
    /// 播放结束推荐卡里指针停留的那张卡的 bvid（同上，与相关视频列表**分开存**：
    /// 两份列表可能同时可见，同一支视频也可能同时出现在两边，共用一个字段会
    /// 让"划过 A 列表的卡、B 列表里同 bvid 的卡一起亮"）。
    ended_hover: Option<String>,

    // ── 一次性小状态 ──
    /// detail 数据加载完成前"立即进播放页"失败提示的兜底
    /// **已经为哪支视频做过选路预热**（`kick_route_prepare` 的去重键）：
    /// 同一支视频只预热一次；换视频才重置。
    prepared_bvid: Rc<RefCell<String>>,
    // ⚠️ 这里原来有 `popup_anchor_x: Rc<Cell<(f64, f64)>>`（手搓浮窗的估算
    // 锚点）。收藏面板改用原生 `Flyout` 后不再需要，字段已删除。

    // ── 定时器（全部由组件持有；重设前先 cancel） ──
    /// 500ms 播放轮询
    poll_timer: Option<ComponentTimer>,
    /// 拖动进度条「松手」短定时器（见 [`DRAG_RELEASE_IDLE_MS`]）。
    ///
    /// **独立于 `poll_timer`**：它不改变 500ms 自唤醒链的节奏，只是在拖动期间
    /// 额外催一次 `Poll`，让松手判定不必等下一次 500ms 相位。
    drag_release_timer: Option<ComponentTimer>,
    /// 1s FPS/诊断采样
    fps_timer: Option<ComponentTimer>,
    /// 1s 控制条静止检查
    controls_timer: Option<ComponentTimer>,
    /// 150ms 交换链 resize 去抖
    resize_timer: Option<ComponentTimer>,
    /// 50ms 内核就绪探测（见 [`OPEN_READY_PROBE_MS`]）：open 在飞/续播待办期间，
    /// 内核一离开 `Opening` 就立刻把 seek/play 交出去（不再等 500ms 采样相位）。
    /// 自唤醒链：`arm_open_ready_probe` → `update(OpenReadyProbe)` → 就绪前续期。
    open_ready_timer: Option<ComponentTimer>,
    /// 一次性定时器注册表：**容量上限 + 淘汰最旧**（防缓慢内存泄漏）
    one_shot_timers: Vec<(u64, ComponentTimer)>,
}

/// 发布时间的显示文本（**按值记忆化**，见 [`PlayerWindow::pubdate_text`]）。
///
/// 返回值是 `Rc<str>`：命中时只克隆引用计数，未命中时才真做一次时区换算 +
/// 格式化并缓存。调用方（详情区每帧渲染）因此不再每帧付一次 `TimeZone::system()`。
fn pubdate_text_cached(
    cache: &Cell<Option<(i64, Rc<str>)>>,
    secs: i64,
) -> Rc<str> {
    if let Some((cached_secs, text)) = cache.take() {
        if cached_secs == secs {
            let hit = text.clone();
            cache.set(Some((cached_secs, text)));
            return hit;
        }
        // 值变了：把旧的放回去再覆盖（下面统一 set）。
        cache.set(Some((cached_secs, text)));
    }
    let text: Rc<str> = Rc::from(fmt_pubdate(secs).as_str());
    cache.set(Some((secs, text.clone())));
    text
}

/// 收藏浮窗的记忆化键：`(收藏夹表版本, 加载/错误态版本)`。
///
/// 两个分量都是"变了才有必要重建内容"的单调计数器（见 `fav_popup_cache`
/// 字段注释）。用 `u64` 而不是存字符串/枚举副本：比较是两次整数比较，O(1)
/// 且零分配。
#[derive(Clone, Copy, PartialEq, Eq)]
struct FavPopupKey {
    folders_rev: u64,
    state_rev: u64,
}

/// 分享浮窗的记忆化项：`(share_feedback 快照, 内容)`。
///
/// `share_feedback` 是浮窗里唯一的可变文本（"已复制链接"之类），其余部分是
/// 常量（标题 + 4 个固定按钮），所以整个内容只需按它失效。
type SharePopupCache = (Option<String>, View);

/// 相关视频列表的记忆化键（见 `PlayerWindow::related_cache`）。
///
/// 三个分量覆盖了 `related_list` 的**全部**输入：
/// * `detail_ptr` —— 详情快照的 `Arc` 地址。换片 / 详情刷新会整体替换
///   `Arc<VideoDetailModel>`，地址必然变化；内容不变时地址也不变。
/// * `hover` —— 当前 hover 的 bvid（只影响被 hover 的那一张卡的
///   `hover_lift` / 边框色，所以必须进键）。
/// * `related_len` —— 兜底：万一哪天有路径**原地**改 `related`（不换 Arc），
///   长度变化至少能让缓存失效，不至于显示过期列表。
///
/// ⚠️ 加新输入到 `related_list` 时**必须同步加进这个键**，否则会出现
/// "数据变了但列表不刷新"。这正是记忆化的固有代价（`fav_popup_cache` 同款约定）。
#[derive(PartialEq)]
struct RelatedCacheKey {
    detail_ptr: usize,
    hover: Option<String>,
    related_len: usize,
}

impl PlayerWindow {
    // ===================== 定时器（自唤醒链） =====================

    /// 启动/续接 500ms 播放轮询（自唤醒链：update 收到 Tick 后再起下一个）。
    fn arm_poll(&mut self, cx: &ComponentContext<Self>) {
        if let Some(t) = self.poll_timer.take() {
            t.cancel();
        }
        self.poll_timer = Some(cx.set_timeout(Duration::from_millis(500), PlayerMsg::Poll));
    }

    /// （重）启动拖动进度条的「松手」短定时器。
    ///
    /// 每次 `Slider` 值变化都调用：先 `cancel` 掉上一个再重排，所以它只在
    /// **值静止 [`DRAG_RELEASE_IDLE_MS`] 之后**才真正到期 —— 等价于"拖动停顿
    /// 即松手"，而不再依赖 500ms 轮询链的相位（旧行为实测平均多等 880ms）。
    fn arm_drag_release(&mut self, cx: &ComponentContext<Self>) {
        if let Some(t) = self.drag_release_timer.take() {
            t.cancel();
        }
        self.drag_release_timer = Some(cx.set_timeout(
            Duration::from_millis(DRAG_RELEASE_IDLE_MS),
            PlayerMsg::DragRelease,
        ));
    }

    /// 拖动停稳：把最终位置**合并成一次** seek 提交。
    ///
    /// 与 `poll_tick` 里那段松手判定同语义、同去重标志（`drag_active`），
    /// 两者互为兜底：本方法先跑就把 `drag_active` 清掉，`poll_tick` 那次的
    /// `replace(false)` 会拿到 `false` 而跳过；反之若本方法因借用冲突没提交，
    /// 会把 `drag_active` **还原成 true** 让轮询路径接住。
    ///
    /// **合并而非丢弃**：拖动全程一次 seek 都不发（由 `on_value_changed` 决定），
    /// 这里只发停稳后的最终值。
    fn commit_drag_release(&mut self) {
        self.drag_release_timer = None;
        // 值还在变（用户仍在拖）：不提交，下一次值变化会重新 arm。
        // 用**墙钟**读取——`last_value_at` 由 Slider 回调以墙钟写入（见
        // `poll_tick` 里 `value_age` 的注释），两者口径必须一致。
        if wall_now_ms().saturating_sub(self.last_value_at.get()) < DRAG_RELEASE_IDLE_MS {
            return;
        }
        if !self.drag_active.replace(false) {
            return; // 已被 poll_tick 的兜底路径提交过
        }
        let target_ms = self.last_shown_pos.get();
        let Ok(mut guard) = self.player.try_borrow_mut() else {
            // 借用冲突（别处正持 Player）→ 把标志还回去，让 500ms 轮询兜底。
            self.drag_active.set(true);
            return;
        };
        let Some(p) = guard.as_mut() else {
            self.drag_active.set(true);
            return;
        };
        let pos_ms = (p.position() * 1000.0) as u64;
        // 与当前播放位置相差不足 800ms 就不 seek：拖动幅度极小的情况发一次
        // seek 要付完整的解码器 flush + 重缓冲代价，得不偿失。
        if target_ms.abs_diff(pos_ms) > 800 {
            let now_ms = now_ms();
            // 记录 seek 目标供 `shown_pos` 锁定（seek 异步，期间 position 仍是
            // 旧值；不锁会导致进度条跳回原位）。
            self.last_seek_at.set(now_ms);
            self.last_seek_target.set(target_ms);
            p.seek(target_ms as f64 / 1000.0);
        }
    }

    /// 启动/续接 1s FPS + 诊断采样。
    fn arm_fps(&mut self, cx: &ComponentContext<Self>) {
        if let Some(t) = self.fps_timer.take() {
            t.cancel();
        }
        self.fps_timer = Some(cx.set_timeout(Duration::from_secs(1), PlayerMsg::Fps));
    }

    /// 启动/续接 1s 控制条静止检查（静止超 3s 自动隐藏）。
    fn arm_controls(&mut self, cx: &ComponentContext<Self>) {
        self.arm_controls_after(cx, Duration::from_millis(1000));
    }

    /// 同 [`Self::arm_controls`]，但可指定延时。
    ///
    /// 用于"控制条还没到自动隐藏时间"时**按剩余时间精确重排**（见
    /// `PlayerMsg::ControlsTick` 分支）：固定 1s 一拍会在稳态下每秒白触发一次
    /// 整窗重建，而到点那一刻是算得出来的。
    fn arm_controls_after(&mut self, cx: &ComponentContext<Self>, delay: Duration) {
        if let Some(t) = self.controls_timer.take() {
            t.cancel();
        }
        self.controls_timer = Some(cx.set_timeout(delay, PlayerMsg::ControlsTick));
    }

    // ===================== 内核就绪探测链（起播/续播的时机源） =====================

    /// 内核状态快照（`None` = Player 尚未挂载或正被借用）。只读且不持有借用。
    fn kernel_state(&self) -> Option<PlayerState> {
        self.player
            .try_borrow()
            .ok()
            .and_then(|g| g.as_ref().map(|p| p.state()))
    }

    /// 侧栏/简介是否应当收起（"画面占满可用空间"这个姿态成立）。
    ///
    /// = [`Self::fullscreen`] **或** [`Self::panel_collapsed`]。
    ///
    /// ⚠️ **所有布局分支都必须读这个方法，不要直接读 `fullscreen`**；
    /// 只有 Win32 窗口样式（真全屏）才读 `fullscreen`。
    /// 曾经只有一个 `fullscreen` 同时管"窗口无边框"和"布局收起"两件事，
    /// 合并导致中间档（收侧栏但仍是窗口）无法表达。拆分后新增布局分支时
    /// 若误读 `fullscreen`，就会出现"全屏了侧栏还在"或"只是铺满却把窗口
    /// 也变无边框"这类错位。Win32 窗口样式（`apply_window_fullscreen`）
    /// 那一处才读 `fullscreen`。
    fn panel_is_hidden(&self) -> bool {
        self.fullscreen || self.panel_collapsed
    }

    /// 真全屏：无边框铺满**当前显示器**（Win32 直调；reactor 0.101 没有
    /// `WindowPresenter`/全屏 API）。
    ///
    /// 进入时保存窗口原样式与外框，退出时原样恢复。重复进入不会覆盖已保存的
    /// 原始状态（快速连点/状态漂移时不会把"全屏后的样式"当成原始样式存下来）。
    /// 句柄来自本窗口的 `run_window` 登记，多开时不会改错窗。
    fn apply_window_fullscreen(&self, on: bool) {
        use windows::Win32::Foundation::{HWND, RECT};
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_STYLE, GetWindowLongPtrW, GetWindowRect, HWND_NOTOPMOST, HWND_TOPMOST,
            SWP_FRAMECHANGED, SWP_NOOWNERZORDER, SWP_SHOWWINDOW, SetWindowLongPtrW,
            SetWindowPos, WS_OVERLAPPEDWINDOW, WS_POPUP,
        };

        let raw = self.hwnd.get();
        if raw == 0 {
            diag_log("[fullscreen] 窗口句柄尚未登记，跳过 Win32 全屏切换");
            return;
        }
        let hwnd = HWND(raw as *mut core::ffi::c_void);
        unsafe {
            if on {
                if self.fullscreen_saved.borrow().is_none() {
                    let mut rect = RECT::default();
                    if let Err(error) = GetWindowRect(hwnd, &mut rect) {
                        diag_log(&format!("[fullscreen] GetWindowRect 失败: {error}"));
                        return;
                    }
                    let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
                    *self.fullscreen_saved.borrow_mut() = Some(SavedWindowFrame { style, rect });
                }
                let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                    diag_log("[fullscreen] GetMonitorInfoW 失败，保留当前窗口位置与大小");
                    return;
                }
                let m = info.rcMonitor;
                let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
                let borderless = (style & !(WS_OVERLAPPEDWINDOW.0 as isize)) | WS_POPUP.0 as isize;
                SetWindowLongPtrW(hwnd, GWL_STYLE, borderless);
                // 必须是 TOPMOST：任务栏本身是置顶窗口，普通无边框窗口即使
                // 铺满整个显示器，任务栏仍会画在它上面（用户实测"全屏了
                // 任务栏还在"）。退出时恢复 NOTOPMOST，不能让它一直压着别的应用。
                if let Err(error) = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    m.left,
                    m.top,
                    m.right - m.left,
                    m.bottom - m.top,
                    SWP_FRAMECHANGED | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
                ) {
                    diag_log(&format!("[fullscreen] SetWindowPos(进入) 失败: {error}"));
                }
                diag_log(&format!(
                    "[fullscreen] 进入全屏 rect={},{},{},{}",
                    m.left,
                    m.top,
                    m.right - m.left,
                    m.bottom - m.top
                ));
            } else {
                let saved = self.fullscreen_saved.borrow_mut().take();
                let Some(saved) = saved else {
                    return;
                };
                SetWindowLongPtrW(hwnd, GWL_STYLE, saved.style);
                let r = saved.rect;
                if let Err(error) = SetWindowPos(
                    hwnd,
                    Some(HWND_NOTOPMOST),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_FRAMECHANGED | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
                ) {
                    diag_log(&format!("[fullscreen] SetWindowPos(退出) 失败: {error}"));
                }
                diag_log("[fullscreen] 退出全屏，恢复原窗口样式与外框");
            }
        }
    }

    /// （重）启动 50ms 内核就绪探测链（幂等：已有在飞的探测就只保留一个）。
    fn arm_open_ready_probe(&mut self, cx: &ComponentContext<Self>) {
        if self.open_ready_timer.is_some() {
            return; // 已在飞：下一次探测到期后会自己续期
        }
        self.open_ready_timer = Some(cx.set_timeout(
            Duration::from_millis(OPEN_READY_PROBE_MS),
            PlayerMsg::OpenReadyProbe,
        ));
    }

    /// 探测到期：内核还开着就续期，一旦离开 `Opening` 就**立刻**把欠下的
    /// seek/play 交出去（详见 [`OPEN_READY_PROBE_MS`]）。
    ///
    /// 只做这一件事——不复用 `PlayerMsg::Poll`（那条链上挂着固定周期的策略与
    /// 诊断采样，重排相位会让它们的采样频率翻倍）。
    fn open_ready_probe(&mut self, cx: &ComponentContext<Self>) {
        self.open_ready_timer = None;
        // 没有欠账 → 停链（自唤醒链的终止条件，不无条件续拍）
        if !self.resume_after_heal.load(Ordering::Relaxed) {
            return;
        }
        // 先只读探测：内核还在 Opening（或 Player 尚未挂载）→ 续期，不做任何写操作。
        let state = self.kernel_state();
        match state {
            // open 失败：自愈换源归 500ms 轮询（它要按候选链重开、还要记 host
            // 失败分），这里不插手也不续期。
            Some(PlayerState::Error) => {
                diag("[ready-probe] 内核 Error → 停链，交轮询自愈换源");
                return;
            }
            Some(PlayerState::Opening) | None => {
                self.arm_open_ready_probe(cx);
                return;
            }
            Some(_) => {}
        }
        let Ok(mut guard) = self.player.try_borrow_mut() else {
            self.arm_open_ready_probe(cx); // 借用冲突：留一拍，欠账标记不会丢
            return;
        };
        let Some(p) = guard.as_mut() else {
            drop(guard); // RefMut 带 Drop：先结束借用再取 &mut self（见本文件既有模式）
            self.arm_open_ready_probe(cx);
            return;
        };
        // 欠下的渲染恢复在这里一并补做。`open_settled`（100ms 收尾）真机实测
        // 常没跑到（2026-10-08：4 次开播里 3 次没有 `[timer100]` 行，而
        // `arm_one_shot` 注册**成功**）——收尾没跑 → 渲染一直暂停 → 首帧直到
        // 500ms 轮询兜底才上屏（日志里那句 `[render] poll 补做欠下的…`）。
        // 内核离开 Opening 这一拍正是"该恢复渲染"的时刻，`resume_rendering` 幂等。
        if self.pending_render_resume.get() {
            p.resume_rendering();
            self.pending_render_resume.set(false);
            diag("[render] 就绪探测补做欠下的 resume_rendering");
        }
        match p.state() {
            // 内核就绪的这一拍：把续播 seek 与 play 顺序交出去
            //
            // `resume_when_ready` / `resume_correct_if_playing` 是关联函数
            // （所需 self 状态以字段引用传入）：`p` 借自 `self.player` 期间
            // 调 `&mut self` 方法会 E0502，字段级拆分借用与之共存。
            PlayerState::Ready => Self::resume_when_ready(
                p,
                &self.start_gate_deadline_ms,
                &self.detail,
                &self.heal_resume_pos_ms,
                &self.resume_after_heal,
                &self.resume_seek_sent,
                &mut self.play_state,
                self.surface_attached,
            ),
            // 已经在播（`pending_play` 抢跑 / 用户手动播）但位置不对 → 纠偏
            PlayerState::Playing => Self::resume_correct_if_playing(
                p,
                &self.heal_resume_pos_ms,
                &self.resume_after_heal,
                &self.start_gate_deadline_ms,
                &self.resume_seek_sent,
            ),
            // Paused/Stopped：用户自己的暂停意图优先，不动它，也不续期
            _ => return,
        }
        drop(guard); // 显式结束 RefMut（带 Drop，borrow 会活到作用域末尾）
        // 还有欠账（例如起播门槛还没到）→ 继续探；已落定则停链。
        if self.resume_after_heal.load(Ordering::Relaxed) {
            self.arm_open_ready_probe(cx);
        }
    }

    /// 记下"要等内核就绪才能执行的续播"，并启动就绪探测链。
    ///
    /// 用在**不能立刻动手**的场合：内核还在 `Opening`（playback worker 尚未创建，
    /// `seek` 会以 "no media is open" 失败、裸 `play` 只会排队成 `pending_play`
    /// 然后从 0 开播）。把目标位记成"欠账"，由探测链在内核就绪的那一拍
    /// seek→play（顺序不能反，理由见 [`Self::resume_when_ready`]）。
    ///
    /// `resume_secs` ≤ 1.0 视为"没有续播目标"（首帧附近，不值得付一次重新拉流），
    /// 此时只欠一次"就绪即播"。
    fn defer_play_until_ready(&mut self, resume_secs: f64, cx: &ComponentContext<Self>) {
        if resume_secs > 1.0 {
            // 新的续播会话：之前那条流上发出的 seek 已作废
            self.resume_seek_sent.set(false);
            self.heal_resume_pos_ms
                .store((resume_secs * 1000.0) as u64, Ordering::Relaxed);
        }
        self.resume_after_heal.store(true, Ordering::Relaxed);
        self.play_state.buffering = true;
        diag(format!(
            "[resume] 内核未就绪 → 欠一次续播 @{resume_secs:.1}s（{}ms 就绪探测链已启动）",
            OPEN_READY_PROBE_MS
        ));
        self.arm_open_ready_probe(cx);
    }

    /// 内核 **Ready** 这一拍要做的全部续播动作：先 seek 到位、再 play。
    ///
    /// 调用点有两处，但**只有这一段实现**：
    /// ① [`Self::open_ready_probe`]：内核刚离开 `Opening` 的那一拍（探测链）；
    /// ② [`Self::poll_tick`] 的 500ms 采样点（兜底——探测链注册失败 / 被借用
    ///    冲突挡掉时，续播仍然会在下一拍发生，只是晚一点）。
    ///
    /// # 为什么顺序必须是 seek → play
    ///
    /// play/seek 都是异步命令，`seek()` 在**发送时**读 `inner.state` 决定
    /// `resume_after_seek`：若先 play，此刻 state 还是 Ready（play 尚未被 worker
    /// 处理）→ `resume_after_seek=false` → worker 执行 seek 后引擎转 Paused，
    /// 续播失效、新源从头播。先 seek（Ready→Paused，时钟落在目标位）再 play
    /// （Paused→Playing，从目标位继续），与画质/分P 切换的续播顺序一致。
    ///
    /// # 为什么不能要求 `!p.is_playing()`
    ///
    /// 切档/换源的 open 在 Erika Opening 状态时排队 `pending_play`（core.rs：
    /// `Opening → pending_play`，Ready 后自动播放）——bg_open 完成后
    /// `is_playing()` 已是 true，加上 `!is_playing` 就会跳过 seek → 新源从头播
    /// （"播一小段跳回开头重播"的根因）。无论内核是否已自动播，都要 seek 归位；
    /// 未播（切档前暂停）则补 play。
    ///
    /// # 起播缓冲门槛（只等 1 秒量）
    ///
    /// 点播放后内核从空窗起步，直接开播＝边播边从零爬坡，供给爬坡期跟不上消费
    /// 就冻帧干等。但门槛本身不能高：2026-09-14 的 `%TEMP%\bili-rs-diag.log` 实证
    /// 过一次 12.9 秒黑屏——`[start-gate] 窗口 0.25MB <1MB → 等待自然预读，8s
    /// 兜底放行`，随后 8 秒里 `dl=524288B` 一动不动；等满兜底才放行，而放行后
    /// 同一份源 1 秒内就爬到 0.9MB/393KB/s——等待白白换来 8 秒黑屏。
    /// 门槛取「1 秒码率」：正常网络 Ready 时已握有 1 个 256KB 段，条件当场满足、
    /// 零等待；真慢网最多等下面的兜底值。
    ///
    /// ⚠️ **门槛期不重复发 seek**：进入门槛期时已经把那一次 seek 发出去了
    /// （它才是让内核开始回填字节的原因），放行时只补 play——重复 seek 会在
    /// worker 里**再排一次队**（见 [`resume_seek_action`]）。
    fn resume_when_ready(
        p: &mut Player,
        start_gate_deadline_ms: &Arc<AtomicU64>,
        detail: &Arc<Mutex<Option<Arc<VideoDetailModel>>>>,
        heal_resume_pos_ms: &Arc<AtomicU64>,
        resume_after_heal: &Arc<AtomicBool>,
        resume_seek_sent: &Rc<Cell<bool>>,
        play_state: &mut PlayState,
        surface_attached: bool,
    ) {
        // **面板还没挂到内核上就先别 play**：play 会起音频，而画面要等交换链
        // present（面板没挂就没有 Rendering 事件 → 渲染循环不跑）——否则用户
        // 只听到声音、屏幕还是黑的。欠账（`resume_after_heal`）保持不动，
        // 50ms 就绪探测链 / 500ms 轮询下一拍再看；面板挂载由
        // `ensure_surface_attached` 完成。
        //
        // 这条门只在"open 抢在面板 realize 之前"时才起作用（这正是
        // `ensure_player_created` 让 open 提前的代价）；内核就绪晚于面板挂载的
        // 常规路径（真机观测：面板 ~900ms、Ready ~1.15s）恒不触发。
        if !surface_attached {
            play_state.buffering = true;
            return;
        }
        let gate_nd = p.network_diag();
        let gate_window = gate_nd
            .video
            .cache_end
            .saturating_sub(gate_nd.video.cache_start);
        let gate_wall = now_ms();
        let gate_deadline = start_gate_deadline_ms.load(Ordering::Relaxed);
        let gate_open = gate_deadline != 0 && gate_wall >= gate_deadline;
        let gate_qn = detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| d.current_qn)
            .unwrap_or(80);
        // 1 秒码率的字节数 = 需求 bps / 8；下限 128KB 防止低码率档把门槛压到
        // "零"（那样等于没有门槛）。
        let gate_start_at = ((policy::qn_demand_bps(gate_qn) / 8.0) as u64).max(128 * 1024);
        if gate_window < gate_start_at && !gate_open {
            if gate_deadline == 0 {
                start_gate_deadline_ms
                    .store(gate_wall + GATE_FALLBACK_MS, Ordering::Relaxed);
                let pos_ms0 = heal_resume_pos_ms.load(Ordering::Relaxed);
                Self::issue_resume_seek(p, resume_seek_sent, pos_ms0, false);
                // **不调用 p.preload**：UI 路径上的 preload 与播放内核锁互斥
                // （实测整窗冻结）。
                diag(format!(
                    "[start-gate] 窗口 {:.2}MB < 门槛 {:.2}MB → {}ms 兜底放行（seek 已先交出，让内核开始回填）",
                    gate_window as f64 / 1_048_576.0,
                    gate_start_at as f64 / 1_048_576.0,
                    GATE_FALLBACK_MS
                ));
            }
            // 门槛未到：欠账保持（探测链/轮询下一拍再看）
            play_state.buffering = true;
            return;
        }
        start_gate_deadline_ms.store(0, Ordering::Relaxed);
        resume_after_heal.store(false, Ordering::Relaxed);
        let pos_ms = heal_resume_pos_ms.load(Ordering::Relaxed);
        let was_playing = p.is_playing();
        Self::issue_resume_seek(p, resume_seek_sent, pos_ms, false);
        if !was_playing {
            p.play();
        }
        diag(format!(
            "[resume] 内核 Ready → 续播 @{:.1}s（{}）",
            pos_ms as f64 / 1000.0,
            if was_playing {
                "内核已自动播，seek 归位"
            } else {
                "seek 已交出，补 play"
            }
        ));
        play_state.is_playing = true;
        play_state.buffering = false;
    }

    /// 续播 seek 的**唯一发射点**（去重 + 诊断都收在这里）。
    ///
    /// `force`：播放中纠偏用（位置**真的**落在别处，必须纠），无视"同一目标只发
    /// 一次"的约束。
    fn issue_resume_seek(
        p: &mut Player,
        resume_seek_sent: &Rc<Cell<bool>>,
        pos_ms: u64,
        force: bool,
    ) {
        let already_sent = resume_seek_sent.get();
        if !resume_seek_action(pos_ms, already_sent, force) {
            if pos_ms > 1000 && already_sent && !force {
                diag(format!(
                    "[resume] 续播 seek @{:.1}s 已在本次会话交出过 → 不再重发（避免 worker 里排第二次队）",
                    pos_ms as f64 / 1000.0
                ));
            }
            return;
        }
        p.seek(pos_ms as f64 / 1000.0);
        resume_seek_sent.set(true);
    }

    /// 续播**纠偏**：已经在播但位置明显低于续播目标 → 立即 seek 归位；已到目标
    /// 位 → 续播完成，清掉欠账。
    ///
    /// 这条路径存在的前提是"内核可能自己从 0 开播了"（`pending_play` 抢跑 /
    /// 用户手动 play）。它**不走去重**（`force=true`）：能走到这里就说明位置真的
    /// 不对，必须纠。
    fn resume_correct_if_playing(
        p: &mut Player,
        heal_resume_pos_ms: &Arc<AtomicU64>,
        resume_after_heal: &Arc<AtomicBool>,
        start_gate_deadline_ms: &Arc<AtomicU64>,
        resume_seek_sent: &Rc<Cell<bool>>,
    ) {
        if !p.is_playing() {
            return;
        }
        let pos = p.position();
        let resume_target = heal_resume_pos_ms.load(Ordering::Relaxed) as f64 / 1000.0;
        if resume_target > 1.0 && pos < resume_target - 5.0 {
            Self::issue_resume_seek(p, resume_seek_sent, (resume_target * 1000.0) as u64, true);
            diag(format!(
                "[resume] 播放中纠偏 {pos:.1}s → {resume_target:.1}s（内核已自行从 0 开播）"
            ));
        } else {
            resume_after_heal.store(false, Ordering::Relaxed);
            heal_resume_pos_ms.store(0, Ordering::Relaxed);
            start_gate_deadline_ms.store(0, Ordering::Relaxed);
        }
    }

    /// 注册一个一次性定时器（容量 16、淘汰最旧——防缓慢内存泄漏）。
    fn arm_one_shot(&mut self, cx: &ComponentContext<Self>, delay: Duration, msg: PlayerMsg) {
        self.one_shot_timers.push((
            ONE_SHOT_TID.fetch_add(1, Ordering::Relaxed),
            cx.set_timeout(delay, msg),
        ));
        while self.one_shot_timers.len() > 16 {
            // 被淘汰的 `ComponentTimer` 在 Drop 时取消定时器。
            let _ = self.one_shot_timers.remove(0);
        }
    }
}

// ===================== Component =====================

impl Component for PlayerWindow {
    type Input = String;
    type Message = PlayerMsg;

    fn create(input: &String, cx: &ComponentContext<Self>) -> Self {
        let bvid = input.clone();
        // 外观变更广播：设置页改完，靠这条消息把本窗口叫醒重绘。
        //
        // **必须用 `subscribe_checked`**（而不是 `subscribe`）：`subscribe`
        // 把回调包成 `move || { notify(); true }`——**永远报告"还活着"**，
        // 于是窗口关闭后这条订阅仍留在全局订阅表里（其闭包里的 `sender` 也
        // 一起被吊住）。播放窗口是"一条视频一个实例"，列表随开窗次数**线性增长**，
        // 每次设置页改外观都要遍历并调用一堆已死窗口的 sender。
        // `subscribe_checked` 的回调返回 `bool`（是否继续存活），
        // `notify_subscribers` 会把返回 false 的条目剔掉；窗口关闭后
        // `sender.send` 失败 → 返回 false → 下次广播即回收。
        // 同款写法需求还在 `window/live.rs` / `window/up.rs`（不在本次改动范围）。
        let appearance_tx = cx.sender();
        subscribe_checked(move || {
            // `LocalSender::send` 直接返回 `bool`（是否投递成功）——窗口关闭后
            // send 失败 → 返回 false → `notify_subscribers` 下次广播即回收条目。
            appearance_tx.send(PlayerMsg::AppearanceChanged)
        });
        // 画质菜单：快照槽 + **构造一次**的回调（理由见字段注释：Menu 的帧间
        // 相等性只认同一个 `Rc`——捕获型闭包的 Callback identity 恒为 None）。
        let quality_menu_state = Rc::new(RefCell::new(Vec::<(u64, String, bool)>::new()));
        let sender = cx.sender();
        let quality_pick_cb = {
            let state = quality_menu_state.clone();
            // ⚠️ 迁移：新版 `Menu` 回调派发的是菜单项 **key**（旧版派发的是 label）。
            // quality 菜单的 key 形如 `q{idx}`，直接按下标回快照取 qn。
            sender.callback(move |key: Key| {
                // 菜单回调拿到的是 **label（显示文本）**、不是 key（reactor 的
                // `MenuFlyoutItem::Click` 派发 `EventPayload::String(label)`）。
                //
                // 按**档位描述**精确匹配回快照取 qn：描述来自 B 站返回的
                // `detail.qualities`，同一支视频内不会重复；禁用项（带"（会员）"
                // 后缀）不派发点击，也不会误匹配。
                //
                // 匹配不中时**什么都不做**（保持当前档），绝不 `unwrap_or(AUTO_QN)`
                // ——那会把"没解析出来"伪装成"用户选了自动"（这正是旧注释担心的
                // 那类静默错误）。
                let idx = key
                    .as_str()
                    .and_then(|s| s.strip_prefix('q'))
                    .and_then(|s| s.parse::<usize>().ok());
                let qn = idx.and_then(|i| state.borrow().get(i).map(|(qn, _, _)| *qn));
                match qn {
                    Some(qn) => PlayerMsg::SetQn(qn),
                    None => {
                        diag(format!(
                            "[qn] 菜单回调 key 未匹配到档位（{key:?}），保持当前画质"
                        ));
                        PlayerMsg::Noop
                    }
                }
            })
        };
        // 编码菜单回调：载荷是 **label**（显示文本），反查回 `Codec`（同
        // `quality_pick_cb`）。
        //
        // 用**前缀**匹配而不是全等：`codec_combo` 的菜单项会带 ` · 当前` /
        // ` · 偏好` 后缀（标出实际在播与下次默认），全等必然失配。三个短名
        // "AVC" / "HEVC" / "AV1" 互不为彼此的前缀，所以 `starts_with` 无歧义。
        //
        // 匹配不中时什么都不做并记诊断 —— 绝不 `unwrap_or(默认)`，那会把"没解析
        // 出来"伪装成"用户选了 AVC"。
        let codec_pick_cb = {
            let sender = cx.sender();
            // ⚠️ 迁移：新版派发 **key**（`codec:avc` / `codec:hevc` / `codec:av01`）。
            sender.callback(move |key: Key| {
                let picked = key.as_str().and_then(|k| {
                    crate::model::Codec::ALL
                        .into_iter()
                        .find(|c| c.menu_key() == k)
                });
                match picked {
                    Some(c) => PlayerMsg::SetCodec(c),
                    None => {
                        diag(format!("[codec] 菜单回调 key 未匹配到编码（{key:?}），保持当前编码"));
                        PlayerMsg::Noop
                    }
                }
            })
        };
        // 字幕（CC）菜单 + 预设色块回调（同款缓存；色块必须捕获自己的色值，
        // 是"捕获型闭包"的典型样本，只能靠实例字段拿稳定 identity）。
        let subtitle_menu_state = Rc::new(RefCell::new(Vec::<String>::new()));
        let subtitle_pick_cb = {
            let state = subtitle_menu_state.clone();
            // ⚠️ 迁移：新版派发 **key**（`sub{i}`），直接取下标。
            sender.callback(move |key: Key| {
                // 同 `quality_pick_cb`：载荷是 label 而非 key/索引，只能反查。
                // 槽里的 label 表由 `subtitle_menu_labels` 保证**逐项唯一**
                // （重复的 `lan_doc` 会补 ` · lan` 后缀），所以 `position` 不会
                // 把第 2 条轨道的点击解析成第 1 条。
                //
                // 匹配不中时**什么都不做**并记一条诊断——绝不 `unwrap_or(0)`：
                // 那会把"没解析出来"伪装成"用户关掉了字幕"，正是旧注释担心的
                // 那类静默错误。
                let idx = key
                    .as_str()
                    .and_then(|s| s.strip_prefix("sub"))
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|i| *i < state.borrow().len());
                match idx {
                    Some(i) => PlayerMsg::SubtitleSelect(i),
                    None => {
                        diag(format!(
                            "[subtitle] CC 菜单回调 key 未匹配到轨道（{key:?}），保持当前选择"
                        ));
                        PlayerMsg::Noop
                    }
                }
            })
        };
        let subtitle_color_cbs: Vec<Callback<()>> = SUBTITLE_COLOR_PRESETS
            .iter()
            .map(|(rgba, _)| {
                let rgba = *rgba;
                sender.callback(move |()| PlayerMsg::SubtitleColorPreset(rgba))
            })
            .collect();
        // **把自己窗口的句柄登记到全局**，供"点新视频时复用本窗口"用。
        //
        // 为什么需要：`request_player_window` 这类深层回调没有 `ComponentContext`，
        // 拿不到窗口句柄；而 `WindowRef::replace_root` 只在**组件生命周期调用期间**
        // 受理（reactor 的既有约束，与 `request_activate`/`request_close` 同门）——
        // 所以句柄必须在 `create` 里取出来存着，等根组件在它自己的 `update` 里
        // 用（那才是合法的投递时机）。
        // 登记本窗口句柄：`run_window` 是**唯一**能在组件生命周期内拿到
        // `WindowHandle` 的入口（`as_raw()` 即 HWND）。登记后
        // `request_player_window` 才能用 `IsWindow` 判活并把换片请求转交给本窗口。
        // 投递一条 `Noop` 只为满足签名（真正的工作是登记本身）。
        // 句柄同时存进组件字段：真全屏要在**本窗口**上改样式/位置，不能靠
        // 进程级 `PLAYER_HWND`（那是"最后打开的那个播放窗"，多开时会改错窗）。
        let hwnd_slot = Rc::new(Cell::new(0isize));
        let _ = cx.run_window({
            let hwnd_slot = hwnd_slot.clone();
            move |handle| {
                let raw = handle.as_raw();
                hwnd_slot.set(raw as isize);
                register_player_window(raw);
                PlayerMsg::Noop
            }
        });
        let mut window = Self {
            bvid: bvid.clone(),
            player: Rc::new(RefCell::new(None)),
            panel_proxy: None,
            surface_attached: false,
            surface: ElementRef::new(),
            surface_scale: Rc::new(Cell::new(1.0f32)),
            surface_size: Cell::new((0.0, 0.0)),
            pending_size: Rc::new(Cell::new(None)),
            comment_scroll_ref: ElementRef::new(),
            thread_scroll_ref: ElementRef::new(),
            comment_scroll_armed: Rc::new(Cell::new(false)),
            thread_scroll_armed: Rc::new(Cell::new(false)),
            detail: Arc::new(Mutex::new(None)),
            expected_bvid: Arc::new(Mutex::new(bvid.clone())),
            detail_error: false,
            detail_state: ReqState::Idle,
            play_state: PlayState::default(),
            danmaku_enabled: Rc::new(Cell::new(true)),
            max_video_cache_end: Rc::new(Cell::new(0)),
        frontier_frozen: Cell::new(false),
            frontier_stale_logged: AtomicBool::new(false),
            last_video_content_len: AtomicU64::new(0),
            last_audio_content_len: AtomicU64::new(0),
            frontier_settle_next: Cell::new(false),
            max_audio_cache_end: Rc::new(Cell::new(0)),
            stable_duration: Rc::new(Cell::new(0.0)),
            api_duration: Rc::new(Cell::new(None)),
            duration_candidate: Rc::new(Cell::new(0.0)),
            duration_candidate_ticks: Rc::new(Cell::new(0)),
            notice_set_at_ms: Arc::new(AtomicU64::new(0)),
            rate_ref: Rc::new(Cell::new(1.0f64)),
            play_requested: 1,
            // **初值给 1（= 用户已经表达了播放意图）**：播放窗口只会由
            // `window_bus::WindowRequest::Player` 打开，而那来自用户点击卡片
            // ——"点了就是要看"，不该让 open 完成、内核 Ready 之后停在那里
            // 等用户再点一次播放（旧实现初值 0 → `wants_play` 恒 false →
            // 进来黑屏转圈、必须手点播放才开始）。
            play_req_atomic: Arc::new(AtomicU32::new(1)),
            last_handled_play_req: Arc::new(AtomicU32::new(0)),
            preload_pending: Arc::new(AtomicBool::new(false)),
            resume_after_heal: Arc::new(AtomicBool::new(false)),
            heal_resume_pos_ms: Arc::new(AtomicU64::new(0)),
            retry_sources: Arc::new(Mutex::new(Vec::new())),
            retry_index: Arc::new(AtomicUsize::new(0)),
            same_url_retried: Arc::new(AtomicBool::new(false)),
            heal_exhausted: Arc::new(AtomicBool::new(false)),
            heal_reload_at: Arc::new(AtomicU64::new(0)),
            auto_qn: Rc::new(Cell::new(playback::is_auto())),
            // 初始值 = 偏好解析出的请求档（"自动"档在这里落成实际请求的 qn）。
            // 之后每次画质切换 / 策略升降档都会覆盖它。
            video_qn: Arc::new(AtomicU64::new(resolve_request_qn(playback::load()))),
            switch_notice: None,
            switch_page: 0,
            url_probe: Arc::new(Mutex::new(None)),
            probe_state: ReqState::Idle,
            last_good_pos_ms: Arc::new(AtomicU64::new(0)),
            play_url_deadline_ms: Arc::new(AtomicU64::new(0)),
            deadline_refresh_token: Arc::new(AtomicU64::new(0)),
            sb_segments: Arc::new(Mutex::new(Vec::new())),
            sb_toast: None,
            sb_skipped_once: Arc::new(Mutex::new(HashSet::new())),
            sb_manual: Arc::new(Mutex::new(None)),
            recovered_ticks: Arc::new(AtomicU32::new(0)),
            abr_last_downshift_ms: Arc::new(AtomicU64::new(0)),
            stall_ticks: Arc::new(AtomicU32::new(0)),
            stall_last_pos_ms: Arc::new(AtomicU64::new(u64::MAX)),
            stall_last_reopen_ms: Arc::new(AtomicU64::new(0)),
            starve_ticks: Arc::new(AtomicU32::new(0)),
            healthy_ticks: Arc::new(AtomicU32::new(0)),
            // 初值 = 未知（无估计）：窗口满时回落实测供给，与改造前行为一致
            link_tp: Cell::new(policy::LinkThroughput::new()),
            start_gate_deadline_ms: Arc::new(AtomicU64::new(0)),
            net_notice_active: Arc::new(AtomicBool::new(false)),
            source_opened_at_ms: Arc::new(AtomicU64::new(0)),
            // u64::MAX = 哨兵（任何真实键都不可能等于它），首个 tick 必定写入
            poll_last_key: Cell::new(u64::MAX),
            prev_playing: Cell::new(false),
            // 与原来的进程级 static 初值一致：u64::MAX 表示"还没有基线"
            last_video_dl: Cell::new(u64::MAX),
            last_audio_dl: Cell::new(u64::MAX),
            last_video_growth_ms: Cell::new(0),
            last_audio_growth_ms: Cell::new(0),
            // 0 = "从未动作过"（宿主读时映射成冷却 u64::MAX）
            last_source_switch_ms: Cell::new(0),
            last_upshift_ms: Cell::new(0),
            last_preload_dl: Cell::new(u64::MAX),
            last_preload_growth_ms: Cell::new(0),
            last_preload_switch_ms: Cell::new(0),
            ended_marked: Cell::new(false),
            // 拖拽/控制条锚点：初值 0 = "从未"（哨兵语义与原来的进程级 static 一致）
            controls_last_active_at: Cell::new(0),
            controls_ping_at: Rc::new(Cell::new(0)),
            slider_hover_ping_at: Rc::new(Cell::new(0)),
            // 控制条初值可见（与 `controls_visible: true` 同源）
            controls_visible_cell: Rc::new(Cell::new(true)),
            last_value_at: Rc::new(Cell::new(0)),
            last_shown_pos: Rc::new(Cell::new(0)),
            drag_active: Rc::new(Cell::new(false)),
            last_prog_update_at: Rc::new(Cell::new(0)),
            // 初值给哨兵而不是 0：0 是合法的"位置 0ms"，首帧用户若正好在开头附近
            // 拖拽会被值匹配误判成程序刷新（吞掉第一次拖拽）。哨兵不可能是真实值。
            last_prog_value: Rc::new(Cell::new(u64::MAX)),
            last_seek_at: Cell::new(0),
            last_seek_target: Cell::new(0),
            poll_state_code: Cell::new(u8::MAX),
            last_poll_log_at: Cell::new(0),
            last_poll_state_code: Cell::new(u8::MAX),
            last_report_at: Cell::new(0),
            last_progress_save_ms: Cell::new(0),
            fps_last_frames: Cell::new(0),
            fps_last_presented: Cell::new(0),
            fps_last_rendered: Cell::new(0),
            fps_last_decoded: Cell::new(0),
            fps_last_drops: Cell::new(0),
            fps_last_skipped: Cell::new(0),
            fps_last_dl_v: Cell::new(0),
            fps_last_dl_a: Cell::new(0),
            fps_last_dl_at: Cell::new(0),
            fps_last_req_v: Cell::new(0),
            fps_last_req_a: Cell::new(0),
            ui_frames: Rc::new(Cell::new(0)),
            tick_us: Rc::new(Cell::new(0)),
            pending_render_resume: Cell::new(false),
            open_in_flight: Cell::new(false),
            prep_inflight: Rc::new(RefCell::new(None)),
            prep_wait_since: Cell::new(0),
            open_error: None,
            quality_menu_state,
            quality_pick_cb,
            codec_pick_cb,
            subtitle_menu_state,
            subtitle_pick_cb,
            subtitle_color_cbs,
            danmaku: Arc::new(Mutex::new(None)),
            danmaku_state: ReqState::Idle,
            danmaku_raw: Arc::new(Mutex::new(None)),
            danmaku_merge_slot: Arc::new(Mutex::new(None)),
            danmaku_merge_stats: None,
            // 起始值取"当前版本"：打开播放窗口本身不该触发一次无意义的重算
            danmaku_merge_rev: Rc::new(Cell::new(merge_rev())),
            // 同上：窗口创建时 `danmaku_style_ref` 立刻就是按磁盘那次 `load()`
            // 建的，与当前规则版本天然一致，不该在首个 tick 再重读一遍。
            danmaku_rule_rev: Rc::new(Cell::new(block_words_rev())),
            fullscreen: false,
            panel_collapsed: false,
            hwnd: hwnd_slot,
            fullscreen_saved: RefCell::new(None),
            ended: false,
            ever_played: false,
            ever_played_ref: Arc::new(AtomicBool::new(false)),
            fps_text: "UI -- fps".to_string(),
            diag_open: false,
            diag_net: NetworkDiag::default(),
            diag_stats: DiagSnapshot::default(),
            resume_pos: Rc::new(Cell::new(0.0f64)),
            opened_once: Rc::new(Cell::new(false)),
            switch_playing: Rc::new(Cell::new(None)),
            resume_seek_sent: Rc::new(Cell::new(false)),
            // 打开播放器时先显示控制条（PiliPlus / 网页端同款）：用户需要立刻看到
            // 播放与进度控件；随后 3 秒无鼠标活动会由 ControlsExit/超时逻辑自动隐藏。
            controls_visible: true,
            subtitle_tracks: Arc::new(Mutex::new(Vec::new())),
            subtitle_idx: Rc::new(Cell::new(0usize)),
            pending_subtitle: Arc::new(Mutex::new(None)),
            subtitle_track_id: Cell::new(None),
            subtitle_style: subtitle::load(),
            style_open: false,
            color_picker_open: false,
            danmaku_style: danmaku::load(),
            danmaku_style_ref: Rc::new(RefCell::new(danmaku::load())),
            danmaku_style_open: false,
            comments: Arc::new(Mutex::new(Arc::new(Vec::new()))),
            comment_cursor: Arc::new(Mutex::new(None)),
            comment_is_end: Arc::new(AtomicBool::new(false)),
            comment_fetch_seq: 0,
            comments_gen: Arc::new(AtomicU64::new(0)),
            comment_sort: 0,
            comment_total: Arc::new(Mutex::new(0)),
            comment_error: Arc::new(Mutex::new(None)),
            comment_state: ReqState::Idle,
            thread_root: None,
            thread_replies: Arc::new(Mutex::new(Arc::new(Vec::new()))),
            thread_loaded_pages: Arc::new(AtomicU32::new(0)),
            thread_total: Arc::new(Mutex::new(0)),
            thread_is_end: Arc::new(AtomicBool::new(false)),
            thread_fetch_seq: 0,
            thread_state: ReqState::Idle,
            thread_gen: Arc::new(AtomicU64::new(0)),
            active_tab: 0,
            toview_req: 0,
            toview_state: ReqState::Idle,
            has_like: false,
            has_coin: false,
            has_fav: false,
            rel_state: ReqState::Idle,
            share_feedback: None,
            action_req: None,
            action_state: ReqState::Idle,
            followed: false,
            follow_blocked: false,
            follow_query_state: ReqState::Idle,
            follow_action_req: 0,
            follow_state: ReqState::Idle,
            danmaku_input: Arc::new(Mutex::new(String::new())),
            danmaku_send_state: ReqState::Idle,
            danmaku_input_open: false,
            danmaku_was_playing: Rc::new(Cell::new(false)),
            comment_input: Arc::new(Mutex::new(String::new())),
            reply_input: Arc::new(Mutex::new(String::new())),
            comment_like_overrides: HashMap::new(),
            comment_like_rollback: HashMap::new(),
            comment_like_inflight: HashSet::new(),
            expanded_comments: HashSet::new(),
            reply_target: None,
            pending_comment: Arc::new(Mutex::new(None)),
            comment_send_req: 0,
            comment_send_state: ReqState::Idle,
            sent_rpid: Arc::new(Mutex::new(None)),
            fav_folders: Arc::new(Mutex::new(Vec::new())),
            fav_popup_cache: Rc::new(RefCell::new(None)),
            share_popup_cache: Rc::new(RefCell::new(None)),
            related_cache: Rc::new(RefCell::new(None)),
            fav_folders_rev: Arc::new(AtomicU64::new(0)),
            fav_state_rev: Arc::new(AtomicU64::new(0)),
            pubdate_text: Cell::new(None),
            fav_state: ReqState::Idle,
            fav_add_req: None,
            fav_in_folders: Arc::new(Mutex::new(HashSet::new())),
            fav_probe_state: ReqState::Idle,
            fav_remove_state: ReqState::Idle,
            image_viewer: None,
            image_saved_hint: None,
            danmaku_send_cb: sender.callback(|_: ()| PlayerMsg::SendDanmaku),
            danmaku_typed_last_log: (usize::MAX, 0),
            fav_add_state: ReqState::Idle,
            drag_tip_ms: 0,
            slider_width: Rc::new(Cell::new(0.0f64)),
            cover_hover: false,
            slider_hover: false,
            slider_hover_pos: None,
            sprite_plan: None,
            sprite_frames: Rc::new(RefCell::new(SpriteFrameCache::new())),
            sprite_pages: Arc::new(Mutex::new(Vec::new())),
            sprite_decode_busy: false,
            sprite_decode_started_at: None,
            sprite_target_frame: None,
            related_hover: None,
            ended_hover: None,
            prepared_bvid: Rc::new(RefCell::new(String::new())),
            poll_timer: None,
            drag_release_timer: None,
            fps_timer: None,
            controls_timer: None,
            resize_timer: None,
            open_ready_timer: None,
            one_shot_timers: Vec::new(),
        };
        // 交换链桥代理：必须在任何 Player 创建之前就位（Erika attach 时要指针）。
        window.panel_proxy = Some(Box::new(PanelProxy {
            vtbl: &PANEL_PROXY_VTBL,
            surface: window.surface.clone(),
        }));
        // 进入窗口即拉详情（open 等在后面）
        window.load_detail(cx);
        window.arm_poll(cx);
        window.arm_fps(cx);
        window.arm_controls(cx);
        window
    }

    /// **窗口根视图换了新 input** —— 走的是 reactor 的 `replace_root`。
    ///
    /// 这是"单播放窗 + 换片"的主路径：`app.rs` 消费 `WindowRequest::Player`
    /// 时先试 [`request_player_window`]，成功就换掉本窗口的根（**不新开窗**），
    /// 而组件**实例不变** —— 播放位置、画质偏好、面板开关、诊断开关全部保留。
    ///
    /// 为什么接到 `switch_bvid` 而不是自己写一套换片逻辑：那条路径已经踩过坑
    /// 并且修好了 —— 切前必须 `save_progress_now()`（`reset_for_new_bvid` 内部
    /// 会 `p.stop()`，之后再存读到的 `position()` 恒为 0，**暂停中切视频会整段
    /// 丢进度**）。另写一套必然再踩一次。
    ///
    /// `switch_bvid` 自己判 `bvid == self.bvid` 时 return，所以换到同一个视频
    /// 不会白跑一趟 `reset_for_new_bvid`。
    fn input_changed(&mut self, input: &String, cx: &ComponentContext<Self>) {
        diag(format!("[pw] input_changed：{} → {}", self.bvid, input));
        self.switch_bvid(input.clone(), cx);
    }

    fn update(&mut self, msg: PlayerMsg, cx: &ComponentContext<Self>) {
        match msg {
            PlayerMsg::AppearanceChanged => {}
            // ── 交换链 / 尺寸 ──
            PlayerMsg::Surface(ev) => self.on_surface(ev, cx),
            PlayerMsg::SurfaceResize => self.on_surface_resize(),

            // ── 生命周期 ──
            PlayerMsg::SetBvid(bvid) => self.switch_bvid(bvid, cx),
            PlayerMsg::ReloadDetail => self.retry_detail(cx),
            PlayerMsg::DetailDone(result) => self.on_detail_done(result, cx),
            PlayerMsg::ProbeDone(_ok) => {
                self.probe_state = req_ok();
            }
            PlayerMsg::SourcesReady(key) => {
                // 候选链已由后台线程写进进程级缓存（见 `kick_route_prepare` /
                // `ensure_sources_prepared`）：先清掉 in-flight 记账，再**立刻重跑
                // 一次 `maybe_open`**——开播的提交点就在那里接上（候选没备好时它
                // 只起准备就返回，绝不提交，所以这一拍才可能真的 open）。
                //
                // 键只用来对账，**不打进日志**：它是两条带签名的直链。
                {
                    let mut slot = self.prep_inflight.borrow_mut();
                    if slot.as_ref().is_some_and(|(k, _)| *k == key) {
                        *slot = None;
                    }
                }
                diag("[prep] 候选链已就绪（后台线程）→ 重试 open");
                self.maybe_open(cx);
            }
            PlayerMsg::DanmakuDone(result) => {
                self.danmaku_state = req_state(result);
                // 合并统计从 Arc 槽搬到渲染期读的字段（与 `feed_danmaku` 同一条
                // 时序：槽 → UI 线程字段）。失败分支不覆盖旧值——面板不该在
                // "陈旧响应"那一拍闪成"尚未拉到弹幕"。
                if let Some(stats) = self.danmaku_merge_slot.lock().unwrap().take() {
                    self.danmaku_merge_stats = Some(stats);
                }
                if self.danmaku_state.is_success() {
                    self.feed_danmaku();
                }
            }
            PlayerMsg::RequestPlay => {
                // 播放请求 +1 → 触发 open（实时计数供 open 完成的 timer 判定）
                self.play_req_atomic.fetch_add(1, Ordering::Relaxed);
                self.play_requested = self.play_requested.wrapping_add(1);
                self.maybe_open(cx);
            }

            // ── 播放状态 ──
            PlayerMsg::SetPlaying(playing) => self.play_state.is_playing = playing,
            PlayerMsg::SetRate(rate) => {
                self.rate_ref.set(rate);
                self.play_state.rate = rate;
            }
            // 音量：必须同时写内核。`poll_tick` 每 500ms 用 `p.volume()`
            // 回读内核真值覆盖 `play_state.volume`——只改状态会在下一轮询
            // 被拨回（滑块弹回原位、音量实际不可调）。
            PlayerMsg::SetVolume(volume) => {
                if let Ok(mut guard) = self.player.try_borrow_mut()
                    && let Some(p) = guard.as_mut()
                {
                    p.set_volume(volume);
                }
                self.play_state.volume = volume;
            }
            // 音量增量（↑/↓）：读内核**当前**值再叠加，并同步回写状态。
            // 内核读取失败（借用冲突）时整条跳过：宁可这半秒不调音量，也不能
            // 写一个与内核不一致的状态（下一轮询会用 p.volume() 拨回）。
            PlayerMsg::AdjustVolume(delta) => {
                if let Ok(mut guard) = self.player.try_borrow_mut()
                    && let Some(p) = guard.as_mut()
                {
                    let next = (p.volume() + delta).clamp(0.0, 1.0);
                    p.set_volume(next);
                    self.play_state.volume = next;
                }
            }
            // 弹幕开关：**必须同时写内核**（`Player::set_danmaku_enabled` →
            // Erika presenter 的 `config.enabled`；Erika 在 `!enabled` 时直接
            // 不再产出弹幕图元，是真正的"隐藏"而不是遮一层）。
            //
            // 这里此前只写了两份宿主状态、**没有调用内核**——对照下面的音量
            // （`SetVolume`）就能看出缺口：那颗按钮亮/灰一切正常（ToggleButton
            // 是受控属性，宿主状态同步成功），画面上的弹幕却一条不少。用户
            // 2026-09-14 反馈的"点击亮了还是灰了，弹幕都依旧存在，完全失效"
            // 就是这个断点。控制条上那颗按钮的注释（"接 Erika
            // set_danmaku_enabled"）描述的是**应当如此**，而代码并非如此。
            //
            // `try_borrow_mut` 失败（借用被渲染期占用）时会丢掉这一次写入，
            // 而弹幕开关不会有"下一次"——由 `poll_tick` 里的
            // `sync_danmaku_enabled` 兜底对齐，不依赖用户再点一次。
            PlayerMsg::SetDanmakuOn(on) => {
                self.danmaku_enabled.set(on);
                self.play_state.danmaku_on = on;
                if let Ok(mut guard) = self.player.try_borrow_mut()
                    && let Some(p) = guard.as_mut()
                {
                    p.set_danmaku_enabled(on);
                } else {
                    diag("[danmaku] 开关写入时 player 正被借用，转交 poll 兜底对齐");
                }
            }
            // 画质菜单（用户手动选具体档位 / 切回"自动"）：`QnSource::Manual`
            // —— 这是**唯一**允许改写 `auto_qn` 的来源。
            PlayerMsg::SetQn(qn) => self.switch_qn_request(qn, QnSource::Manual, cx),
            PlayerMsg::SetCodec(c) => self.switch_codec_request(c, cx),
            PlayerMsg::SetPage(cid) => self.switch_page_request(cid, cx),
            PlayerMsg::StreamReady(api_dur) => {
            self.seed_api_duration(api_dur);
            self.maybe_open(cx);
        }
            PlayerMsg::HealReload(result) => match result {
                Ok(notice) => {
                    if let Some(text) = notice {
                        self.switch_notice = Some(text);
                    }
                    // 新 URL 已写回 detail → 重新走 open（本轮 open 已在上次
                    // 进入时提前返回，没有拿旧 URL 开流）
                    self.maybe_open(cx);
                }
                Err(e) => {
                    diag(format!("[open] 降级重拉 play_url 失败: {e}"));
                    // **失败也必须把过渡提示收回去**（与上面的 `StreamFailed`
                    // 同一条理由）：`switch_notice` 是渲染期的悬浮提示，带
                    // 200 alpha 的黑底、且 `is_hit_test_visible(false)`（不吃
                    // 点击）、**没有任何自动消失计时器**——只有显式置 None 才
                    // 会消失。此前这个分支只打一行诊断就返回，于是
                    // `3573-3589` 在"所选镜像多次失败"时挂上的那条提示
                    // （"所选镜像多次失败，本视频已临时改用官方源播放"）会
                    // **永久挂屏**：重拉失败不再有后续动作，30 秒节流期内也
                    // 没有任何新提示覆盖它。用户 2026-09-14 反馈的"提示一小段
                    // 文字然后在那里卡住不动"即此。
                    self.switch_notice = None;
                    // `resume_after_heal` 同样要清：它由 open_settled 的
                    // Opening 分支置位（"Ready 后补 seek + play"），而本轮
                    // 重拉没有产生新的 open，残留的 true 会让 poll 在**下一次
                    // 换源**时拿一个早已过期的目标位置去 seek。
                    self.resume_after_heal.store(false, Ordering::Relaxed);
                }
            },
            PlayerMsg::StreamFailed(e) => {
                diag(format!("[switch] 拉流失败: {e}"));
                let mut prev = self.play_state.clone();
                prev.is_playing = false;
                prev.buffering = false;
                self.play_state = prev;
                // 失败必须把"切换态"清干净：
                // - `switch_notice` 是渲染期的"正在切换画质…"浮层，不清就**永久挂屏**；
                // - `switch_playing` 是 `open_settled` 用来恢复播放/暂停的"切换前
                //   状态"，残留的 `Some(false)` 会命中那条 `else if switch_now ==
                //   Some(false)` 分支 → 用户之后真正点的那次播放被吞掉（点了不播）。
                self.switch_notice = None;
                self.switch_playing.set(None);
            }
            PlayerMsg::SetFullscreen(on) => {
                // 先落状态再动窗口：Win32 调用失败时布局仍按用户意图切换，
                // 至少不会"点了没反应"（失败会打诊断，见 apply_window_fullscreen）。
                self.fullscreen = on;
                self.apply_window_fullscreen(on);
            }
            PlayerMsg::SetPanelCollapsed(on) => {
                // 「铺满窗口」是**窗口内**的姿态：只收侧栏/简介，窗口边框与标题栏
                // 原样保留。只有真全屏才动 Win32 窗口样式。
                //
                // 若当前是真全屏，这个按钮就是"还原"：先退出全屏，再按新的铺满值
                // 落状态。旧实现只把 `fullscreen` 置 false 却仍把 `on` 写进
                // `panel_collapsed`，而按钮的点击值来自 `panel_is_hidden()`
                //（全屏时恒为 true）→ 发过来的是 `false`，于是"退出全屏"永远
                // 只能靠另一个按钮，这个按钮在全屏下点了没反应。
                let (fullscreen, panel_collapsed) = panel_collapse_transition(self.fullscreen, on);
                if fullscreen != self.fullscreen {
                    self.fullscreen = fullscreen;
                    self.apply_window_fullscreen(false);
                }
                self.panel_collapsed = panel_collapsed;
                diag_log(&format!(
                    "[window] 铺满窗口 -> {panel_collapsed}（fullscreen={fullscreen}）"
                ));
            }
            PlayerMsg::Poll => {
                self.poll_tick(cx);
                self.arm_poll(cx);
            }
            PlayerMsg::Fps => {
                let (net, snap) = self.fps_tick();
                // 每秒打一次「位置/时长/前沿」两条链。开销是两次 `format!`
                // （几百字节）+ 4 条日志，相对 1/s 的频率可忽略；换来的是"刚进
                // 来就满条""缓冲恒 0%"这类**只能复现一次**的症状下次直接有据。
                //
                // ⚠️ **无条件**打（不依赖 `diag_open`）。
                //
                // 之前只有上面那个门控分支，结果整份日志里 `[frontier]`/`[pos]` 一条
                // 都没有 —— 而用户截图里面板是开着的。唯一解释：那份日志来自**面板
                // 没打开过的会话**，证据被门控吞了。
                //
                // 教训：给"只能复现一次的症状"留凭据时，**不能把打点挂在另一个
                // 症状的前提上**。"面板开着才会看面板"听着成立，可用户复现完关掉
                // 面板、日志又被下一次运行覆盖，证据就断了 —— 而这类症状
                // （进度条一进来就满 / 缓冲恒 0%）恰恰**只能复现一次**。
                self.log_cache_frontier_chain();
                self.log_position_chain();
                // 诊断快照**直接写字段，不发消息**（见下）。
                //
                // ⚠️ **每条消息都会触发一次整窗 view() + 全量 reconcile**
                //（reactor 的 `dispatch` 在 `update` 之后无条件 `render_view`）。
                // 这里原本是「`SetDiagNet` 无条件发 + `SetDiagStats` 只在浮层开着时发」，
                // 于是默认配置下**每秒固定两次**全树重建：`Fps` 本身一次，
                // `SetDiagNet` 又白送一次。
                //
                // 中途试过把 `SetDiagNet` 的门控改成「控制条可见 || 浮层开」，
                // 但**这个判据在播放稳态下恒为真**（`controls_visible` 初值就是
                // true，自动隐藏要 3s 静止，用户一看视频就在动鼠标）—— 等于没改。
                //
                // 正解：`fps_tick()` 本身就返回 `&mut self` 上下文里的普通方法调用，
                // **不是回调**，直接 `self.diag_net = net` 即可。当初写成消息是为了
                // 遵守"回调只排队消息"的组件纪律（见 `fps_tick` 尾部注释），
                // 但那条纪律约束的是**事件回调**，不约束 `update` 分支里调用的方法。
                // 直接赋值省掉整整一次消息往返 + 一次整窗重建，语义完全等价
                //（同一拍内写完，紧接着的 `render_view` 就能读到新值）。
                self.diag_net = net;
                // 内核统计仍然只在浮层开着时落状态：默认配置下 `stats` 没有读者，
                // 而 `SetDiagStats` 是**独立**的一条消息（会再触发一次重建）。
                // 浮层打开那一刻 `SetDiagOpen` 会补发 `Fps`，所以不会显示陈旧值。
                if get().debug_overlay {
                    let _ = cx.sender().send(PlayerMsg::SetDiagStats(Box::new(snap)));
                }
                self.arm_fps(cx);
            }
            PlayerMsg::OpenSettled => self.open_settled(cx),
            PlayerMsg::ResumeRender => {
                if let Ok(mut guard) = self.player.try_borrow_mut()
                    && let Some(p) = guard.as_mut()
                {
                    p.resume_rendering();
                    // 配对恢复已完成 → 撤掉"欠一次 resume"标记（poll 兜底据此判断）
                    self.pending_render_resume.set(false);
                }
            }
            // 内核就绪探测（见 [`OPEN_READY_PROBE_MS`]）
            PlayerMsg::OpenReadyProbe => self.open_ready_probe(cx),

            // ── 控制条显隐 ──
            PlayerMsg::ControlsActivity => {
                // 单调钟（policy_now_ms）：`controls_last_active_at` 只用于
                // **间隔测量**（自动隐藏判定），墙钟被回拨/校时会把它变成
                // "永远刚交互过"→ 控制条永不自动隐藏。全部读写点已统一到
                // 这个时钟（此处 + ControlsExit + controls_tick）。
                self.controls_last_active_at.set(policy_now_ms());
                let was_hidden = !self.controls_visible;
                self.set_controls_visible(true);
                // 控制条从隐藏变可见这一拍，`diag_net` 可能是很久以前的快照
                //（见 `Fps` 分支：无读者时不发 `SetDiagNet`）→ 缓冲条会先画一条
                // 陈旧值再被下一拍 Fps 纠正，视觉上就是"缓存条跳一下"。
                // 这里补发一次 `Fps`：它既立刻采样，也会把新快照送进状态。
                // 只在**真正由隐转显**时补，指针持续移动不会重复触发。
                if was_hidden {
                    let _ = cx.sender().send(PlayerMsg::Fps);
                }
                // 控制条隐藏时 1s 自唤醒链已停（见 ControlsTick 分支）→ 这里
                // 必须重新起链，否则控制条会**再也不自动隐藏**。
                self.arm_controls(cx);
            }
            PlayerMsg::ControlsTick => {
                // 控制条已经隐藏 → 没有"再隐藏一次"这回事：**停止自唤醒链**。
                // 重新显示由 `ControlsActivity`（指针移动）负责重新起链。
                if !self.controls_visible {
                    return;
                }
                // **只在真的要隐藏时才续拍**。
                //
                // ⚠️ 这里踩过一个坑（2026-10-24 性能专项复核）：原注释写的是
                // "判定到点了才重新武装"，但代码实际是 `if self.controls_visible
                // { arm_controls(cx) }` —— 而 `controls_tick()` 早退时
                // `controls_visible` **仍然是 true**，于是每秒无条件续拍。
                // 而消息一旦到达，`dispatch` 已经在 `update` 之后跑过
                // `render_view`：**整窗重建已经付掉了**，`controls_tick` 内部那个
                // `return` 只省了它自己那几行。等于"以为早退能省钱、其实省不到"。
                //
                // 现在：`controls_tick()` 返回"本拍是否真的隐藏了"。
                //   · 隐藏了 → 链到此为止（本来就不需要再查）；
                //   · 没隐藏 → **按剩余时间精确重排一次**（而不是固定 1s 后再来）。
                //     `controls_last_active_at` 只在交互时刷新，所以"距到点还剩多久"
                //     可以直接算出来，重排后到点即隐藏，语义与 1s 轮询完全一致
                //     （自动隐藏只关心"静止是否已满 3s"，不需要 1s 粒度的重复确认）。
                let hidden = self.controls_tick();
                if hidden {
                    // 已隐藏：不续拍。`ControlsActivity` 会在指针移动时重新起链。
                } else {
                    // 未到点：重排一个**恰好到点**的 one-shot。
                    // 注意拖动中（`dragging`）`controls_tick` 也会返回 false，
                    // 此时"剩余时间"算出来可能是 0 —— 用 50ms 下限兜底，避免
                    // 0ms 定时器空转（拖动结束由 `last_value_at` 过期自然解除）。
                    let idle = policy_now_ms().saturating_sub(self.controls_last_active_at.get());
                    let remain_ms = 3_000u64.saturating_sub(idle).max(50);
                    self.arm_controls_after(cx, Duration::from_millis(remain_ms));
                }
            }
            PlayerMsg::ControlsExit => {
                // 鼠标离开视频区/控制条：**200ms 延迟确认**——期间若落到另一热点
                // （视频区↔控制条跨界，`controls_last_active_at` 被
                // on_pointer_moved 刷新），到达时 idle < 200ms → 不隐藏，避免跨界
                // 闪烁。旧实现是 `schedule_controls_exit_delay` 里的
                // `DispatcherTimer::new_one_shot(200ms)`，新版用 `arm_one_shot`
                // 注册一次性定时器，到点再发一条同消息复核。
                // 与写入端同用单调钟（见 ControlsActivity 分支说明）
                let now = policy_now_ms();
                let idle = now.saturating_sub(self.controls_last_active_at.get());
                if idle < 200 {
                    self.arm_one_shot(cx, Duration::from_millis(200), PlayerMsg::ControlsExit);
                    return;
                }
                diag_log(&format!("[controls] exit-hide idle={idle}ms"));
                self.set_controls_visible(false);
            }

            // ── 诊断 ──
            PlayerMsg::SetDiagOpen(open) => {
                self.diag_open = open;
                // 面板打开这一刻补一次内核采样：关闭期间不送 `SetDiagStats`
                //（省一次 1/s 的整窗重渲染），不补的话打开瞬间会渲染空统计
                //（全 0），要等下一秒才有数据。
                if open {
                    let _ = cx.sender().send(PlayerMsg::Fps);
                }
                // 打开/关闭都打一次前沿链（`SetDiagNet` 是异步消息，此刻读到的还是
                // 上一次的值，但足以判断"整条链是不是全 0"——那才是要查的情况）。
                self.log_cache_frontier_chain();
                self.log_position_chain();
            }
            PlayerMsg::RouteModeChanged(mode) => {
                // **唯一动作入口**：与设置页的模式下拉同一个函数（真源 =
                // `cdn_route_mode.json` + `cdn.json`），面板里不存第二份状态。
                switch_mode(mode);
                diag(format!(
                    "[player] 诊断浮层切换选路模式：{}（与设置页同源；下一次 open 生效）",
                    mode.label()
                ));
            }
            PlayerMsg::SetDiagStats(stats) => self.diag_stats = *stats,

            // ── 字幕 ──
            PlayerMsg::SubtitleSelect(sel) => self.subtitle_select(sel, cx),
            // 样式面板的标量调节：**只改一个字段**（基于当前真实样式，而不是
            // 渲染期快照），再走同一条 apply 路径。样式构造收拢在这里，
            // 渲染期回调才能保持 captureless（identity 稳定，见消息注释）。
            PlayerMsg::SubtitleFontScale(v) => {
                let mut s = self.subtitle_style.clone();
                s.font_scale = v;
                self.apply_subtitle_style(s);
            }
            PlayerMsg::SubtitleOutlineWidth(v) => {
                let mut s = self.subtitle_style.clone();
                s.outline_width = v;
                self.apply_subtitle_style(s);
            }
            PlayerMsg::SubtitleShadowDepth(v) => {
                let mut s = self.subtitle_style.clone();
                s.shadow_depth = v;
                self.apply_subtitle_style(s);
            }
            PlayerMsg::SubtitleMarginV(v) => {
                let mut s = self.subtitle_style.clone();
                s.margin_vertical = v.round() as i32;
                self.apply_subtitle_style(s);
            }
            PlayerMsg::SubtitleBold(on) => {
                let mut s = self.subtitle_style.clone();
                s.bold = on;
                self.apply_subtitle_style(s);
            }
            PlayerMsg::SubtitleColorPreset(rgba) => {
                let mut s = self.subtitle_style.clone();
                s.primary_color_rgba = rgba;
                self.apply_subtitle_style(s);
            }
            PlayerMsg::SubtitleColorRgba(c) => {
                let mut s = self.subtitle_style.clone();
                // Color{r,g,b,a} → 0xRRGGBBAA（Erika 按 to_be_bytes 解析）
                s.primary_color_rgba = ((c.r as u32) << 24)
                    | ((c.g as u32) << 16)
                    | ((c.b as u32) << 8)
                    | (c.a as u32);
                self.apply_subtitle_style(s);
            }
            PlayerMsg::ResetSubtitleStyle => {
                self.apply_subtitle_style(SubtitleStyle::default());
            }
            PlayerMsg::SetStyleOpen(open) => self.style_open = open,
            PlayerMsg::SetColorPickerOpen(open) => self.color_picker_open = open,

            // ── 弹幕样式 / 发送 ──
            PlayerMsg::DanmakuFontSize(v) => {
                let mut s = self.danmaku_style.clone();
                s.font_size = v.round();
                self.apply_danmaku_style(s);
            }
            PlayerMsg::DanmakuOpacity(v) => {
                let mut s = self.danmaku_style.clone();
                s.opacity = v;
                self.apply_danmaku_style(s);
            }
            PlayerMsg::DanmakuOutlineWidth(v) => {
                let mut s = self.danmaku_style.clone();
                s.outline_width = v;
                self.apply_danmaku_style(s);
            }
            PlayerMsg::DanmakuShadowDepth(i) => {
                let mut s = self.danmaku_style.clone();
                s.shadow = i;
                self.apply_danmaku_style(s);
            }
            PlayerMsg::ResetDanmakuStyle => {
                self.apply_danmaku_style(DanmakuStyle::default());
            }
            PlayerMsg::SetDanmakuStyleOpen(open) => self.danmaku_style_open = open,
            PlayerMsg::SetDanmakuInputOpen(open) => self.set_danmaku_input_open(open, cx),
            PlayerMsg::SendDanmaku => self.send_danmaku(cx),
            PlayerMsg::DanmakuTyped(s) => {
                // 诊断：这条消息**能到达**就证明原生 `TextChanged` 绑上了、
                // 事件没被 revision 检查丢掉（用户 2026-09-29 反馈"发弹幕连字都
                // 输入不进去、也点不了发送"，而发送按钮的 `is_enabled` 又依赖
                // `danmaku_input` 是否有内容 —— 两者症状同源，根因必须靠这条日志
                // 定位：日志里有 → 事件通、问题在下游；日志空 → 事件根本没上来）。
                //
                // 只在**长度变化**时记：打字期间可能每帧都来一条，逐条记会把诊断
                // 日志冲垮，反而看不见别的东西。
                let len = s.chars().count();
                let stamp = now_ms();
                if len != self.danmaku_typed_last_log.0
                    || stamp.saturating_sub(self.danmaku_typed_last_log.1) >= 1_000
                {
                    self.danmaku_typed_last_log = (len, stamp);
                    diag(format!("[danmaku] DanmakuTyped 到达 len={len}"));
                }
                *self.danmaku_input.lock().unwrap() = s;
            }
            PlayerMsg::DanmakuSendDone(result) => self.danmaku_send_state = req_state(result),

            // ── 评论区 ──
            // 滚动近底自动加载：守卫都放在这里判——到底 / 加载中时**必须**不拉
            //（游标为 None 会被 `fetch_comments` 当成首页，整体替换列表 → 已读
            // 评论丢失）。
            //
            // ⚠️ 不再有"条数上限"这一条守卫：评论区已虚拟化，内存不随条数线性
            // 增长，用户要能从第一条看到最后一条（2026-10-24 用户明确要求）。
            PlayerMsg::CommentAutoLoad => {
                if !self.comment_state.is_loading()
                    && !self.comment_is_end.load(Ordering::Relaxed)
                {
                    self.comment_fetch_seq = self.comment_fetch_seq.wrapping_add(1);
                    self.fetch_comments(cx);
                }
            }
            PlayerMsg::CommentSort(sort) => self.comment_sort_request(sort, cx),
            PlayerMsg::CommentPageDone(result) => self.on_comment_page(result),
            PlayerMsg::OpenThread(rpid) => self.open_thread(rpid, cx),
            PlayerMsg::CloseThread => self.thread_root = None,
            // 回复列表滚动近底自动加载（守卫同 `CommentAutoLoad`；`fetch_replies`
            // 自身也会挡"已到底 / 已达上限"，这里再挡一层"正在加载"防重入）
            PlayerMsg::ReplyAutoLoad => {
                if !self.thread_state.is_loading() {
                    self.thread_fetch_seq = self.thread_fetch_seq.wrapping_add(1);
                    self.fetch_replies(cx);
                }
            }
            PlayerMsg::ReplyPageDone(result) => self.on_reply_page(result),
            PlayerMsg::CommentTyped(s) => {
                *self.comment_input.lock().unwrap() = s;
            }
            PlayerMsg::SendComment => self.send_comment(cx),
            PlayerMsg::ReplyTyped(s) => {
                *self.reply_input.lock().unwrap() = s;
            }
            PlayerMsg::OpenReply(target) => {
                // **只在"换了回复目标"时才清空草稿**。
                //
                // 旧实现每次点「回复」都无条件清空全局 `reply_input`：用户已经打了
                // 半天的字，在点开另一个人的回复框时会**静默消失**（没有任何提示，
                // 也找不回来）。改为：同一目标重复点开（收起→再展开）保留草稿；
                // 换目标才清——不同人/不同楼的回复内容本就该重打，而且不清会把
                // 草稿挂到另一个人的回复框里，发送时发错地方。
                if self.reply_target.as_ref() != Some(&target) {
                    *self.reply_input.lock().unwrap() = String::new();
                }
                self.reply_target = Some(target);
            }
            PlayerMsg::SendReply => self.send_reply(cx),
            PlayerMsg::CancelReply => self.reply_target = None,
            PlayerMsg::CommentSendDone(result) => self.on_comment_send_done(result, cx),
            PlayerMsg::LikeComment(rpid) => self.toggle_comment_like(rpid, cx),
            PlayerMsg::CommentLikeDone(payload) => self.on_comment_like_done(payload.0, payload.1),
            PlayerMsg::ToggleCommentExpanded(rpid) => {
                // `HashSet::insert` 返回"之前不在集合里"= 这次是展开；用它决定
                // 是插入还是移除，省掉一次 `contains` 复查。
                if !self.expanded_comments.insert(rpid) {
                    self.expanded_comments.remove(&rpid);
                }
            }
            PlayerMsg::OpenCommenterUp(mid) => self.open_commenter_up(mid),
            PlayerMsg::SetActiveTab(tab) => self.active_tab = tab,

            // ── 账号互动 ──
            PlayerMsg::Toview => self.request_toview(cx),
            PlayerMsg::ToviewDone(result) => self.toview_state = req_state(result),
            PlayerMsg::Action(action) => self.request_action(action, cx),
            PlayerMsg::ActionDone(bvid, result) => self.on_action_done(&bvid, result),
            PlayerMsg::RelationDone(bvid, result) => self.on_relation_done(&bvid, result),
            PlayerMsg::ShareAction(action) => {
                // 执行结果经 `SetShareFeedback` 回来——与 UI 只排队消息的纪律
                // 一致（进程调用在后台，不再阻塞 UI 线程）。
                self.run_share_action(action, cx);
            }
            PlayerMsg::SetShareFeedback(fb) => self.share_feedback = fb,
            PlayerMsg::ToggleFollow => self.request_follow(cx),
            PlayerMsg::FollowQueryDone(fid, result) => self.on_follow_query_done(fid, result),
            PlayerMsg::FollowDone(fid, result) => self.on_follow_done(fid, result, cx),
            PlayerMsg::FavLoad => self.load_fav_folders(cx),
            PlayerMsg::FavLoaded(result) => self.on_fav_loaded(result, cx),
            PlayerMsg::AddFav(media_id) => self.add_fav(media_id, cx),
            PlayerMsg::FavAddDone(aid, result) => self.on_fav_add_done(aid, result),
            PlayerMsg::FavProbeDone(aid, result) => self.on_fav_probe_done(aid, result),
            PlayerMsg::RemoveFav => self.remove_fav(cx),
            PlayerMsg::FavRemoveDone(aid, result) => self.on_fav_remove_done(aid, result),
            PlayerMsg::OpenImage(url) => self.image_viewer = Some(url),
            PlayerMsg::CloseImage => self.image_viewer = None,
            PlayerMsg::SaveImage(url) => {
                // 存到**用户自己的图片库**（`%USERPROFILE%\Pictures\Bili-rs`），
                // 不是 App 私有目录：图片是要被用户拿去用的，藏在 LOCALAPPDATA 里
                // 等于"存了但永远找不到"。文件名前缀带 bvid，同一个视频的图在相册里
                // 能看出是一组。
                let stem = image_stem(&self.bvid);
                let bvid = self.bvid.clone();
                cx.spawn_background(move |_| {
                    let r = save_image(&url, &stem);
                    PlayerMsg::ImageSaved(r.map(|p| {
                        // 只把路径尾巴留给 UI 提示，整条路径太长会把浮层撑爆。
                        let tail = p.rsplit(['\\', '/']).next().unwrap_or(&p).to_string();
                        format!("{bvid} · {tail}")
                    }))
                });
            }
            PlayerMsg::ImageSaved(Ok(where_to)) => {
                // 成功：把完整路径**摊开**（用户要能自己找得到），提示里给文件名。
                diag(format!("[image] 已保存：{where_to}"));
                self.image_saved_hint = Some(where_to);
            }
            PlayerMsg::ImageSaved(Err(e)) => {
                diag(format!("[image] 保存失败：{e}"));
                self.image_saved_hint = Some(format!("保存失败：{e}"));
            }
            PlayerMsg::OpenUrl(url) => {
                // 失败也走打点（`open_url` 内部已记），这里只补一条便于关联
                // "用户点了哪条评论的链接"—— 失败时静默会让用户以为应用卡了。
                if let Err(e) = open_url(None, &url) {
                    diag(format!("[comment] 打开链接失败: {e}"));
                }
            }
            PlayerMsg::OpenBilibiliVideo(bvid, aid) => {
                // 站内跳转：走全站统一的开窗总线（`WindowRequest::Player`），
                // 与首页卡片、搜索结果、UP 空间投稿列表**同一个入口**。
                //
                // 只有 BV 号时直接用它；只有 AV 号时**先换算成 BV**再入队 ——
                // 开窗总线与 `PlayerWindow` 内部都以 bvid 为准（`expected_bvid`
                // 用来丢弃陈旧响应），塞一个 AV 号进去会让每一条响应都因
                // "期望 bvid 不符"被丢掉（页面永远转圈）。
                if let Some(bvid) = bvid {
                    request(WindowRequest::Player { bvid });
                } else if let Some(aid) = aid {
                    match api::video::bvid_of_aid(aid) {
                        Ok(bvid) => request(WindowRequest::Player { bvid }),
                        // 换算失败（稿件被删 / 接口异常）→ **不给浏览器**。用户点的是
                        // App 内的 B 站视频链接，突然被丢到浏览器会以为应用坏了；
                        // 打点即可，静默的失败对用户毫无帮助。
                        Err(e) => {
                            diag(format!("[comment] AV{aid} 换 BV 失败: {e}"));
                        }
                    }
                }
            }

            // ── 其它 UI ──
            PlayerMsg::SetDragTip(ms) => {
                self.drag_tip_ms = ms;
                // 每次进度条值变化都续期"松手"短定时器：拖动一停就提交 seek，
                // 不必等 500ms 轮询相位（旧行为实测平均多等 880ms，见
                // `DRAG_RELEASE_IDLE_MS` 的文档）。
                self.arm_drag_release(cx);
                // 画面预览：随拖动目标推进后台解码（LRU 去重 + 单槽位防重入）
                self.on_sprite_target(ms as f64 / 1000.0, cx);
            }
            PlayerMsg::DragRelease => self.commit_drag_release(),
            PlayerMsg::SetCoverHover(hover) => self.cover_hover = hover,
            PlayerMsg::SetSliderHover(hover) => {
                self.slider_hover = hover;
                // 离开进度条：悬停坐标失效（下次进入从当前位置重新换算）
                if !hover {
                    self.slider_hover_pos = None;
                }
            }
            PlayerMsg::SetSliderHoverPos(x) => {
                // "鼠标放哪指哪"：x 是进度条局部坐标（DIP），悬停未拖拽时气泡
                // 时间点由它换算；拖动中仍以拖拽值（SetDragTip）为准。
                self.slider_hover_pos = Some(x);
                if !self.slider_hover {
                    return;
                }
                if let Some(secs) =
                    hover_secs_at(x, self.slider_width.get(), self.play_state.duration)
                {
                    self.on_sprite_target(secs, cx);
                }
            }
            PlayerMsg::SpritePlanReady(plan) => self.on_sprite_plan_ready(plan, cx),
            PlayerMsg::SpriteFramesReady { page, frames } => {
                // 复位解码去重位：不管成败，单槽位空出来（失败不重试本格，
                // 但之后的拖动仍能继续请求新格）。
                self.sprite_decode_busy = false;
                let decode_ms = self
                    .sprite_decode_started_at
                    .take()
                    .map(|t| now_ms().saturating_sub(t));
                if frames.is_empty() {
                    diag("[viewpoint] 帧解码/下载失败 → 气泡保持纯时间，下一步拖动不受影响");
                    return;
                }
                let n = {
                    let mut cache = self.sprite_frames.borrow_mut();
                    let mut n = 0usize;
                    for (frame, png) in frames.iter() {
                        cache.insert((page, *frame), png.clone());
                        n += 1;
                    }
                    n
                };
                if let Some(ms_) = decode_ms {
                    diag(format!(
                        "[viewpoint] 帧入缓存 {n} 张（图# {page}）解码耗时 {ms_}ms"
                    ));
                }
                // 帧到达时用户可能已拖到下一格：按最新目标立即续跑（拖动快速
                // 扫过时形成"一格一格追"的流水线，而不是等下一次拖动事件）。
                if let Some(secs) = self.current_sprite_target_secs() {
                    self.on_sprite_target(secs, cx);
                }
            }
            PlayerMsg::SetRelatedHover { bvid, hovered } => {
                // `take` 免克隆：迁移判据只读旧值，随后整体替换
                let slot = self.related_hover.take();
                self.related_hover = hover_owner_after(slot.as_deref(), &bvid, hovered);
            }
            PlayerMsg::SetEndedHover { bvid, hovered } => {
                let slot = self.ended_hover.take();
                self.ended_hover = hover_owner_after(slot.as_deref(), &bvid, hovered);
            }
            PlayerMsg::SetSbToast(toast) => self.sb_toast = toast,
            // 空降助手"手动跳过"：seek 到片段尾（旧实现是渲染期闭包直接
            // `p.seek(end)`；渲染期不持有 Player 借用，改在 update 里执行）
            PlayerMsg::SbSkipManual(ms) => {
                if let Ok(mut guard) = self.player.try_borrow_mut()
                    && let Some(p) = guard.as_mut()
                {
                    p.seek(ms as f64 / 1000.0);
                }
            }
            // 键盘 ← / →：±5s（旧实现直接在快捷键回调里改播放器位置）
            PlayerMsg::SeekBy(delta) => {
                if let Ok(mut guard) = self.player.try_borrow_mut()
                    && let Some(p) = guard.as_mut()
                {
                    p.seek((p.position() + delta).max(0.0));
                }
            }
            // 播放/暂停切换（空格键 / 控制条播放键）。旧实现是回调闭包内
            // 直接操作 Player：在播 → pause；已 open 过 → play；否则递增
            // 播放请求计数触发 open（`maybe_open` 会完整走一次拉流）。
            PlayerMsg::TogglePlay => {
                // 乐观反馈：内核操作成功时记下新状态，随后用 `SetPlaying` 回写
                // 渲染快照（按钮文案 / 暂停版式立刻翻转），500ms 轮询再读回内核
                // 真实状态做校验——两边一致。
                let mut optimistic: Option<bool> = None;
                // 内核还在 Opening 且有续播目标 → 本次 play 不能直接交出去，
                // 记成欠账（见 `play_dispatch`）。`RefMut` 还活着时不能调
                // `&mut self` 的方法，所以先落在这个局部量上。
                let mut deferred: Option<f64> = None;
                let handled = if let Ok(mut guard) = self.player.try_borrow_mut()
                    && let Some(p) = guard.as_mut()
                {
                    if p.is_playing() {
                        p.pause();
                        optimistic = Some(false);
                        true
                    } else if self.opened_once.get() {
                        // 播完后重播：续播位必须归零。`p.play()` 会从当前位置起播，
                        // 而 EOF 之后紧接着 `seek(结尾)` 就是"点一下直接结束" ——
                        // 真机日志实测（判据与理由见 `replay_resume_target`）。
                        let saved = replay_resume_target(
                            p.state(),
                            self.resume_pos.get(),
                            self.play_state.duration,
                        );
                        if saved <= 1.0 {
                            // 归零后要把宿主的显示位置一并拨回 0：进度条停在
                            // 结尾会让"重播"看起来像没生效（内核在播、条不动）。
                            self.play_state.position = 0.0;
                        }
                        if play_dispatch(p.state(), saved) == PlayDispatch::DeferUntilReady {
                            deferred = Some(saved);
                            true // 已受理（欠账记下，由就绪探测链补 play）
                        } else {
                            p.play();
                            optimistic = Some(true);
                            true
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };
                if let Some(saved) = deferred {
                    // 用户明确点了播放：意图计数必须 +1（进入窗口的预载态可能是 0，
                    // `resume_when_ready` 会按 `play_req_atomic > 0` 判定要不要播）。
                    self.play_req_atomic.fetch_add(1, Ordering::Relaxed);
                    self.play_requested = self.play_requested.wrapping_add(1);
                    if saved > 1.0 {
                        self.resume_pos.set(0.0); // 目标位转交给欠账（单一真源）
                    }
                    self.defer_play_until_ready(saved, cx);
                    return;
                }
                if let Some(playing) = optimistic {
                    let _ = cx.sender().send(PlayerMsg::SetPlaying(playing));
                }
                if !handled {
                    // 未 open 过（或借用冲突）：走完整 open 流程
                    self.play_req_atomic.fetch_add(1, Ordering::Relaxed);
                    self.play_requested = self.play_requested.wrapping_add(1);
                    self.maybe_open(cx);
                }
            }
            // 显式空消息：回调里"忽略本次事件"的分支走这里（见枚举注释）
            PlayerMsg::Noop => {}
        }
    }

    fn view(&self, _input: &String, cx: &mut ViewContext<Self>) -> View {
        cx.window_title("Bili-rs 播放");
        // 真全屏不走声明式 API：新版 `WindowVisuals` 没有 `presenter`，
        // `WindowPresenter` 类型也已不存在。`PlayerWindow` 在 `create` 里经
        // `run_window` 存下本窗 HWND，切换时由 `apply_window_fullscreen`
        // 直接调 Win32（去边框 + 铺满当前显示器，退出时恢复原样式与外框）。
        cx.window_visuals(get().apply(WindowVisuals::new().client_size(1120.0, 820.0)));

        // ===== 交换链观察（Erika 渲染表面）=====
        // 每个 mount 注册一次；返回的 `ElementObservation` 挂 guard，卸载即退订。
        // Rendering 事件**不排队**（每帧排队会让整棵树每帧重渲染）：直接在回调
        // 里 tick Erika（与原 `on_rendering` 回调同语义，仅 UI 线程节拍）。
        let surface = self.surface.clone();
        let player = self.player.clone();
        let sender = cx.sender();
        // 帧计数 / tick 耗时必须是**每窗口一份**：进程级 static 下两个播放窗口
        // 的帧计数会合流，各自的 FPS 面板显示的是"两个窗口加起来"的帧率。
        // 渲染回调是 `Fn` 闭包（拿不到 `&mut self`）→ 用 `Rc<Cell<u64>>` 承载。
        let ui_frames = self.ui_frames.clone();
        let tick_us = self.tick_us.clone();
        cx.use_effect_guard("player-surface", (), move || {
            let player = player.clone();
            let sender = sender.clone();
            let ui_frames = ui_frames.clone();
            let tick_us = tick_us.clone();
            surface.observe_surface(move |ev| match ev {
                SwapChainPanelEvent::Rendering => {
                    ui_frames.set(ui_frames.get().wrapping_add(1));
                    // **try_borrow_mut 防闪退**：渲染回调每帧触发，其他 UI 回调
                    //（如 open 的 borrow_mut 持有期间消息泵重入）可能正持有借用。
                    // 冲突时跳过本帧，绝不能 panic——reactor 把回调 panic 视为
                    // 致命错误直接 abort。
                    let Ok(mut guard) = player.try_borrow_mut() else {
                        return;
                    };
                    if let Some(p) = guard.as_mut()
                        && let Some(d) = p.tick()
                    {
                        tick_us.set(d.as_micros() as u64);
                    }
                }
                other => {
                    // 与全仓库一致：`LocalSender::send` 标了 `#[must_use]`，
                    // 发送失败（队列已撤/窗口在关）时事件只能丢弃——显式忽略，
                    // 不要意外变成"看起来处理了"。
                    let _ = sender.send(PlayerMsg::Surface(other));
                }
            })
        });

        // ===== 卸载铁律：窗口/surface 销毁前必须摘链 =====
        // 面板释放后仍在跑的帧 present 会命中悬垂 ISwapChainPanelNative
        // （Microsoft.ui.xaml.dll 访问违规 0xc0000005）。停渲染循环由 Rendering
        // 观察退订承担（guard 卸载），这里补摘除交换链。
        let detach_surface = self.surface.clone();
        cx.use_effect("player-surface-detach", (), move || {
            Some(Box::new(move || {
                if !detach_surface.request_clear_swap_chain(|_| {}) {
                    diag("[surface] 卸载摘链被拒（面板已退订）");
                } else {
                    diag("[surface] 卸载摘链 OK");
                }
            }))
        });

        // ===== 卸载：保存进度 + 停播 + 释放 Player =====
        let teardown_player = self.player.clone();
        let teardown_detail = self.detail.clone();
        cx.use_effect("player-teardown", (), move || {
            let player = teardown_player.clone();
            let detail = teardown_detail.clone();
            Some(Box::new(move || {
                diag("[player-window] cleanup 执行：保存进度 + stop");
                // try_borrow 防闪退（本文件统一约定：`borrow()` 在 UI 线程重入
                // 时会 panic → 进程 abort）。冲突时取不到位置 → saved_pos=0 →
                // 跳过保存；5s 心跳已把进度压到 ≤5s 丢失窗口，不会更差。
                let saved_pos = player
                    .try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|p| p.position()))
                    .unwrap_or(0.0);
                let info = detail
                    .lock()
                    .unwrap()
                    .clone()
                    .map(|d| (d.bvid.clone(), d.aid, d.current_cid));
                if let Some((bvid, aid, cid)) = info
                    && saved_pos > 10.0
                {
                    save_progress(&bvid, saved_pos);
                    // 服务端兜底上报（fn 自带后台线程；未登录内部跳过）
                    report_watch_progress(aid, cid, saved_pos as u64);
                }
                // 立即停止播放（关闭窗口后不得继续出声/解码）
                // **take() 释放 Player**：Player drop 即销毁 Erika runtime。
                // 同样改 try_borrow_mut：冲突时跳过 stop（闭包结束后这份 Rc 也
                // 会被丢弃 → Player 随之 drop，内核运行时一并销毁）。
                if let Ok(mut guard) = player.try_borrow_mut() {
                    if let Some(p) = guard.as_mut() {
                        p.stop();
                    }
                    *guard = None;
                } else {
                    diag("[player-window] cleanup 跳过 stop（player 正被借用）");
                }
                // 关窗即无人再用的两处进程级残留（都是"越开越涨"的账）：
                // ① 外观订阅表里本窗的死条目——reactor 没有窗口销毁回调，不 prune
                //    就随"开窗→关窗"次数**线性增长**（全仓唯一无界增长的表），且
                //    每条死条目还按着该窗口的消息队列（容量上界 4096 条）。
                // ② 候选链缓存（`CANDIDATE_CACHE`）——只为"详情就绪 → 点播放"那个
                //    窗口服务，关窗即无用途；其过期清理只在被读/被写时触发，用户
                //    不再开播就永远留着（cap 64 条，约 0.2~0.5MB）。
                crate::prefs::appearance::prune_dead_subscribers();
                crate::playback::invalidate_candidates();
            }))
        });

        // ===== 渲染 =====
        self.render_body(cx)
    }
}// ===================== 组件方法：交换链 / 详情 / 数据拉取 =====================

impl PlayerWindow {
    /// SwapChainPanel 事件（Rendering 已在观察回调内联处理，此处只剩 Metrics）。
    fn on_surface(&mut self, ev: SwapChainPanelEvent, cx: &ComponentContext<Self>) {
        let SwapChainPanelEvent::Metrics {
            // 面板绑定标识（见 live_window 同名处说明）：尺寸由 pending_size 的
            // 后写覆盖语义保证，不用它做陈旧判定。
            binding: _,
            width,
            height,
            scale_x,
            // 交换链按 DIP 建，纵向缩放不参与换算；仅用于日志里的合成缩放说明。
            scale_y: _,
        } = ev
        else {
            return;
        };
        self.surface_scale.set(scale_x);
        // 诊断浮窗的自适应依据：视频区**实际 DIP 尺寸**（面板浮在它上面，就按它算）。
        // 写在这里而不是 pending_size：pending_size 会被去抖 timer `take()` 掉，
        // 只在"有待处理 resize"时存在；这个字段是"最近一次实测值"，随时可读。
        self.surface_size.set((width, height));
        // **交换链按 DIP 建，不乘合成缩放**：WinUI 的 `SwapChainPanel` 把交换链内容
        // 当作 *DIP 坐标* 映射到面板（`CompositionScale` 只决定它取样的像素密度）。
        // 按物理像素建链会让交换链比面板"大 scale 倍"，屏幕上的表现就是**只显示
        // 视频左上角那一块**、且窗口缩放后内容错位（用户反复反馈的"截取左上区域、
        // 没有把整段视频缩放进播放区"）。
        let pw = width.max(1.0).round() as u32;
        let ph = height.max(1.0).round() as u32;
        diag_log(&format!(
            "[surface] metrics DIP {width:.0}x{height:.0} scale {scale_x:.3} -> {pw}x{ph}（DIP 建链，推迟执行）"
        ));
        // ⚠️ 第三项（Erika 的 `content_scale`）传 **1.0**，不是 `scale_x`。
        //
        // Erika 的契约（`erika/src/core.rs` 的 `SurfaceMetrics` 文档 + 测试）：
        // `physical_extent` 是 GPU 渲染目标的**像素**尺寸、**绝不**由 content_scale
        // 推导；`content_scale` 只负责把"逻辑 UI 单位"换算成"物理像素"
        //（内核用它算弹幕字号 `effective_font_size(.., scale_factor)`、描边偏移、
        // 弹幕滚动时长归一，见 `erika/src/danmaku.rs`）。
        //
        // 而本项目是**按 DIP 建链**（见上），也就是"内核眼中的物理像素"== DIP。
        // 那么逻辑 UI 单位（用户设置的 30px 弹幕字号）→ 渲染目标像素就是 1:1，
        // content_scale 必须是 1.0；传 `scale_x` 会让 200% DPI 屏上的弹幕/字幕
        // **放大两倍**（`30 × 2 = 60`）。
        // 旧代码在这里写 1.0、却在 `attach_panel` 里传真实 `scale_x` —— 两处
        // 口径相反，表现为"首次 resize 之后弹幕/字幕尺寸跳变"。现在统一为 1.0，
        // 并且注释不再宣称"缩放仍通过 scale 供内核换算"（那是一句与代码不符、
        // 且会误导下一位维护者的说明）。
        self.pending_size.set(Some((pw, ph, 1.0)));
        // resize 去抖 + 离屏执行：SizeChanged 内同步重建 DXGI 交换链会与 XAML 布局/
        // 合成重入（0xc0000005 已知诱因）。只记录最新尺寸，150ms 一次性 timer 合并
        // 拖拽期间的连续 resize 后执行。已有挂起 timer 则只更新尺寸（去抖）。
        if self.resize_timer.is_none() {
            self.resize_timer = Some(cx.set_timeout(
                Duration::from_millis(150),
                PlayerMsg::SurfaceResize,
            ));
        }
        // 面板已发布（Metrics 在订阅时即发射）= **窗口已完成布局** → 这时才建内核
        // （`Player::new` 会同步建 D3D11 设备+渲染器，是 UI 线程上的重活，不能提前
        // 到窗口首帧之前，见 `ensure_player_created` 的说明）+ 挂交换链。核建好后
        // `ensure_surface_attached` 末尾会补跑 `maybe_open`，把欠下的 open 提交。
        self.ensure_player_created();
        self.ensure_surface_attached(cx);
    }

    /// 尺寸去抖到期：把 DIP 换算成的物理像素尺寸 + 同一份 DPI 缩放交给 Erika。
    fn on_surface_resize(&mut self) {
        self.resize_timer = None;
        let Some((pw, ph, scale)) = self.pending_size.take() else {
            return;
        };
        // **try_borrow_mut 防闪退**：UI 线程消息泵重入期间其他回调可能正持有
        // player 借用，冲突时把尺寸塞回 pending（`poll_tick` 每 500ms 补做）。
        let Ok(mut guard) = self.player.try_borrow_mut() else {
            diag("[surface] resize 跳过（player 正被借用）");
            self.pending_size.set(Some((pw, ph, scale)));
            return;
        };
        if let Some(p) = guard.as_mut() {
            // **交换链 resize 不再受内核状态约束**（旧实现：`state() == Opening`
            // → 把尺寸塞回 `pending_size` 直接返回，靠 500ms 轮询等 open 结束）。
            //
            // 旧守卫的理由写的是"bg_open 期间 Erika 内部锁状态未知，resize 可能与
            // 拉流线程抢锁致 UI 线程挂起"。逐层核实后**不成立**：
            //   · `Player::resize` → `PresenterRuntime::resize_surface` →
            //     `D3d11Renderer::resize_surface`（`ResizeBuffers` / 重建交换链）
            //     —— 纯渲染面操作，`&mut self` 独占（就是这一次 `try_borrow_mut`）；
            //   · bg_open 线程（`VideoPlaybackEngine::open_with_decoder_resources`）
            //     从不碰 `PresenterRuntime` / renderer：它拿到的
            //     `PlaybackDecoderResources` 在 Windows 上是**空结构体**，
            //     两侧没有共享锁；解码器与渲染器各持一个 D3D11 device，只在
            //     帧导入时按句柄 `OpenSharedResource`。
            // 而旧行为的代价是确定性的：`ensure_surface_attached` 用 960x540 建链，150ms 后
            // 的第一次 resize 若正落在 open 期间就被推迟，交换链会一直停在
            // 960x540 直到 open 结束（慢网数秒），而渲染在 `open_settled`（+100ms）
            // 就已恢复 —— 用户看到"窗口开了但画面尺寸不对"。
            //
            // 尺寸**记账**仍在：`pending_size` 的语义是"请求过但还没落到交换链的
            // 尺寸"，只在玩家借用冲突（上面的 `else` 分支）时才需要重投，
            // `poll_tick` 继续兜底补做。这里不再"跳过"任何一步。
            let state = p.state();
            p.resize(pw, ph, scale);
            if state == PlayerState::Opening {
                diag(format!(
                    "[surface] resize {pw}x{ph} scale={scale:.3}（打开中，直接重建交换链，不推迟）"
                ));
            }
        } else {
            self.pending_size.set(Some((pw, ph, scale)));
        }
    }

    /// 创建播放器内核（`Player::new()`）。幂等。
    ///
    /// # 为什么和面板挂载拆开、且只在窗口布局后调用（2026-10-09 修订）
    ///
    /// 原来是"建内核 + 挂面板"一步、只在 `on_surface`(Metrics) 里做。2026-10-08
    /// 曾把"建内核"提前到 `maybe_open`，想用早提交 `open` 盖住面板 realize 的空等；
    /// 但 `Player::new()` 会**同步创建 D3D11 设备 + 渲染器**，提前到"窗口首帧还没
    /// 画出来"就在 UI 线程上做大活 → 与窗口自身的布局/渲染抢线程，用户看到"先白
    /// 一下、然后啪地全出来"（2026-10-09 反馈）。**已改回**：内核只在 `on_surface`
    /// （窗口已布局）建，`maybe_open` 遇到内核未就绪就本轮不提交、等这里补跑。
    ///
    /// 拆成两个函数只是为了给"面板门"一个清晰落点：挂载成功后的 `surface_attached`
    /// 决定能不能 play（见 [`Self::resume_when_ready`] 的门）——面板没挂就 play 会
    /// 只出声音、画面仍黑。
    fn ensure_player_created(&mut self) {
        // **try_borrow_mut 防闪退**：幂等检查前先拿借用——冲突时跳过本次创建。
        let Ok(mut guard) = self.player.try_borrow_mut() else {
            diag("[play] Player 创建跳过（player 正被借用）");
            return;
        };
        if guard.is_some() {
            return; // 幂等
        }
        let mut p = match Player::new() {
            Ok(p) => p,
            Err(e) => {
                // 诊断 + 可见反馈（stderr 在 GUI 进程里没人看，统一走 diag）
                diag(format!("[play] Player::new failed: {e}"));
                self.open_error = Some(format!("播放器内核初始化失败：{e}"));
                return;
            }
        };
        // 补喂弹幕：弹幕可能在 Player 创建前就已加载完成，喂入时因 player 尚未
        // 就绪而跳过——这里补上，避免播放中 danmaku_items=0。
        // **take() 而非 clone**：热门视频时间线可达数万条（数 MB）。
        if let Some(timeline) = self.danmaku.lock().unwrap().take() {
            p.set_danmaku_timeline(timeline);
            p.set_danmaku_enabled(self.danmaku_enabled.get());
        }
        *guard = Some(p);
    }

    /// 交换链面板 realize（Metrics 到达）→ 把交换链桥挂到内核上（等价旧
    /// `on_mounted`）。幂等：每个内核只挂一次。
    ///
    /// 面板未 realize / 内核尚未创建时早退（内核由 [`Self::ensure_player_created`]
    /// 建，可能早于本方法；见那里的说明）。
    fn ensure_surface_attached(&mut self, cx: &ComponentContext<Self>) {
        if self.surface_attached {
            return; // 幂等
        }
        let raw = match self.panel_proxy.as_ref() {
            Some(proxy) => (&**proxy as *const PanelProxy) as *mut c_void,
            None => return,
        };
        // **try_borrow_mut 防闪退**：冲突时跳过本次挂载，等下一次 Metrics/补挂。
        let Ok(mut guard) = self.player.try_borrow_mut() else {
            diag("[surface] mount 跳过（player 正被借用）");
            return;
        };
        let Some(p) = guard.as_mut() else {
            return; // 内核还没建（maybe_open 会建）
        };
        // `content_scale` 同样传 **1.0**（不是 `surface_scale`）：交换链按 DIP 建，
        // 内核眼中的"物理像素"就是 DIP，逻辑单位换算是 1:1。与 `on_surface` 的
        // `pending_size` 保持同一口径——旧代码这里传真实 DPI、那边传 1.0，两处
        // 相反，首次 resize 后弹幕/字幕尺寸会跳变（见 on_surface 的详细说明）。
        // 初始尺寸 960x540 只在这 150ms 去抖窗口内有效，随后被真实 Metrics 覆盖，
        // 所以口径统一比"初始值更精确"更重要。
        if let Err(e) = p.attach_panel(raw, 960, 540, 1.0) {
            diag(format!("[play] attach_panel failed: {e}"));
            self.open_error = Some(format!("交换链挂载失败：{e}"));
            return;
        }
        // 面板就绪 = 渲染可以跑了：顺带补做欠下的 resume（`open_settled` 收尾
        // 真机实测常没执行，见 `open_ready_probe` 里同款说明）。幂等。
        p.resume_rendering();
        drop(guard);
        self.pending_render_resume.set(false);
        self.surface_attached = true;
        // 面板就绪 → 详情若已到，open effect 之前被 gate 掉的重跑在这里补上
        self.maybe_open(cx);
    }

    // ── 详情 ──

    /// 就地修改详情模型（**写时复制**）。
    ///
    /// `detail` 里存的是 `Arc<VideoDetailModel>`（渲染期只 `Arc::clone`，不再
    /// 深拷贝整个模型），`Arc` 不给 `&mut` → 改字段只能是"复制一份、改完整体
    /// 替换"。调用点全是低频动作（点赞 / 投币 / 收藏），一次深拷贝可忽略；
    /// 换来的是渲染热路径上不再有整模型克隆。
    fn update_detail(&self, f: impl FnOnce(&mut VideoDetailModel)) {
        update_detail_slot(&self.detail, f);
    }

    /// bvid 变化 → 重置播放相关 UI/共享状态（先于新详情到达）。
    fn reset_for_new_bvid(&mut self) {
        // **保留播放意图（保持 1，不清零）**：切视频的入口只有两处——点卡片
        // 开窗、点相关视频/合集/分 P——都是明确的"我要看这个"。旧实现在这里
        // `store(0)`，导致每换一个视频都要手动再点一次播放（用户反馈）。
        // 真正的"预载"语义由 `preload_pending` 单独承担，不靠这个计数区分。
        self.play_req_atomic.store(1, Ordering::Relaxed);
        self.preload_pending.store(false, Ordering::Relaxed);
        self.resume_after_heal.store(false, Ordering::Relaxed);
        self.heal_resume_pos_ms.store(0, Ordering::Relaxed);
        // 换视频必须清掉"最近有效播放位置"：self-heal 在 Error 态用它做续播
        // 回退点（此时 p.position() 已被 Erika 清零）。不清 → 新视频首源失败时
        // 会拿**上一个视频**的进度当续播目标。
        self.last_good_pos_ms.store(0, Ordering::Relaxed);
        // 缓冲前沿**必须一起清**：它是"这条流已经下载到过哪里"的单调观测值，
        // 不清的话新视频的缓冲条会沿用上一个视频的进度（上一条缓到 90%，新视频
        // 一开就显示 90% 缓冲）。这正是用户说的"缓冲只增不减，除非我把整个窗口
        // 关掉从头开始"——换视频等价于"从头开始"。
        // （换源 / 切画质不清：那两种情况缓冲**不该**倒退，新源会自己追上来。）
        self.max_video_cache_end.set(0);
        self.max_audio_cache_end.set(0);
        // 冻结标志同样要清：上一个视频可能是在单实例下正常推进的，冻结标志还
        // 留着会让新视频一进来就显示"不可采信"（而它其实是可采信的）。
        self.frontier_frozen.set(false);
        // 明确声明"下一拍的内核槽还是上一条流的"：换片这一刻宿主比谁都清楚，
        // 而 `note_stream_identity` 那条"总长变了"的信号在两个视频大小恰好
        // 相同时会静默失效（同一集重播、同码率重转码的镜像都可能出现）。
        self.frontier_settle_next.set(true);
        // 时长的稳定状态也必须清：留着上一个视频的 `stable_duration`，新视频的
        // 内核错值会因为"与旧稳定值不符"而直接被判为不可信 → 进度条一直空着
        // 直到新视频的时长稳定满 3 个 tick（多等 1.5s，可接受），但更糟的是
        // 万一两个视频时长接近，旧值会被误认成新视频的真值 → 进度条按旧时长走
        // 到头，看起来像"视频比实际长"。
        self.stable_duration.set(0.0);
        self.duration_candidate.set(0.0);
        self.duration_candidate_ticks.set(0);
        // API 时长也必须清：它是**跟着 cid 走**的，换视频/切分P 后旧值就是错的。
        // 不清的话分 P 切换后进度条会按上一 P 的时长画 —— 而 `StreamReady` 里
        // 重新下发的新值要等到下一次 playurl 才到，中间这一小段是错的量程。
        self.api_duration.set(None);
        self.play_requested = 1; // 与 play_req_atomic 同步：新视频同样是"想播"
        self.switch_page = 0;
        self.switch_notice = None;
        self.ended = false;
        self.ever_played = false;
        self.ever_played_ref.store(false, Ordering::Relaxed);
        self.last_handled_play_req.store(0, Ordering::Relaxed);
        self.detail_error = false;
        self.opened_once.set(false);
        // 新视频 = 旧 open 的结果已无意义（旧流马上会被 stop），清掉在飞标记
        // 与上一次的失败原因，免得新视频的首次 open 被守卫挡掉 / 首页就顶着旧报错。
        self.open_in_flight.set(false);
        // 候选链记账同理：旧视频那批 URL 的候选已经无意义（键含 URL，天然对不上），
        // 但 in-flight 位留着会让新视频的 `ensure_sources_prepared` 走"已等待"
        // 分支——等待时长按旧任务起跑算，新视频一进来就可能直接吃满
        // [`PREPARE_MAX_WAIT_MS`] 而跳过准备。整体清掉，让新视频从头走一遍。
        *self.prep_inflight.borrow_mut() = None;
        self.prep_wait_since.set(0);
        self.open_error = None;
        *self.url_probe.lock().unwrap() = None;
        self.resume_pos.set(0.0);
        self.switch_playing.set(None);
        // 重置评论区（新视频）：整体换一个空 Arc（写侧语义不变），并 +1 代际
        // ——上一支视频在飞的分页响应由此被判为陈旧、整条丢弃。
        *self.comments.lock().unwrap() = Arc::new(Vec::new());
        self.comments_gen.fetch_add(1, Ordering::Relaxed);
        *self.comment_total.lock().unwrap() = 0;
        *self.comment_cursor.lock().unwrap() = None;
        self.comment_is_end.store(false, Ordering::Relaxed);
        *self.comment_error.lock().unwrap() = None;
        self.comment_state = ReqState::Idle;
        // 重置楼中楼下钻视图（新视频）
        self.thread_root = None;
        *self.thread_replies.lock().unwrap() = Arc::new(Vec::new());
        self.thread_gen.fetch_add(1, Ordering::Relaxed);
        self.thread_loaded_pages.store(0, Ordering::Relaxed);
        *self.thread_total.lock().unwrap() = 0;
        self.thread_is_end.store(false, Ordering::Relaxed);
        self.thread_state = ReqState::Idle;
        // 空降助手状态跨视频清空：
        // - `sb_segments` 不清 → 新视频的片段拉回前，poll 会拿**上一个视频的
        //   时间点**做跳过判定，可能凭空 seek 跳片；
        // - `sb_skipped_once` 只增不清与文档「本视频本次播放跳过一次」不符
        //   （同一窗口里切走再切回，SkipOnce 段落不再跳过）；
        // - 手动跳过的激活片段同样要清（否则残留按钮指向旧视频的片段）。
        self.sb_segments.lock().unwrap().clear();
        self.sb_skipped_once.lock().unwrap().clear();
        *self.sb_manual.lock().unwrap() = None;
        // 画面预览（任务 ②）跨视频清空：计划、帧缓存、页字节缓存、解码去重位
        // 与目标格**必须一起清**——旧视频的 plan 会让新视频拖动时按旧网格裁图
        //（错位），旧页字节/旧帧则是纯浪费（新视频键不同，LRU 也会自己逐出，
        // 但解码去重位不清会让新视频的第一次预览请求被错误吞掉）。
        self.sprite_plan = None;
        self.sprite_frames.borrow_mut().clear();
        self.sprite_pages.lock().unwrap().clear();
        self.sprite_decode_busy = false;
        self.sprite_decode_started_at = None;
        self.sprite_target_frame = None;
        self.slider_hover_pos = None;
        // 弹幕原始条目同样跨视频清空：它只服务于"改合并设置后重算"，而重算
        // 的前提是弹幕属于**当前**视频。留着上一个视频的 raw（热门视频 10 万条
        // ≈20MB）不但在新弹幕到达前整份白占内存，还会让新视频加载完成后第一次
        // 改合并设置时**拿旧视频的弹幕去重算**——喂进去的是错屏内容。
        // 与上面几组槽同理：整体换新 + 由 `expected_bvid` 判陈旧响应兜底在飞请求。
        *self.danmaku_raw.lock().unwrap() = None;
        self.danmaku_merge_stats = None;
        *self.danmaku_merge_slot.lock().unwrap() = None;
        // 待喂的弹幕时间线同样必须清。它的消费点是 `feed_danmaku`（`take()`）
        // 与 `ensure_player_created`（补喂），而 `feed_danmaku` 在**播放器正被
        // 借用 / 尚未创建**时会早退并把时间线留在槽里——这个窗口正好覆盖换视频
        // 的前几拍。不清的后果有两层：
        //   ① 内存：热门视频的时间线是多 MB 级，换片后一直常驻到新弹幕到达；
        //   ② 正确性（更严重）：`ensure_player_created` 的补喂是**无条件 take**——
        //      若新视频的面板在这个窗口内重建，它会把**上一个视频的弹幕**
        //      喂进新视频的内核（错屏，且没有任何路径会纠正）。
        *self.danmaku.lock().unwrap() = None;
        // 字幕轨道同理：只在 `fetch_subtitle_tracks`（新详情到达之后才跑）里
        // 被覆盖，中间这一段旧视频的**签名 URL 仍然常驻**，而且 `control_bar`
        // 每帧都在渲染它们（CC 按钮会显示上一个视频的字幕列表）。
        self.subtitle_tracks.lock().unwrap().clear();
        // 三个"按评论 rpid 记账"的表跨视频清空。它们的键空间是**会话级**的
        // （谁在这个窗口里被展开过 / 点过赞），不清则：
        //   ① 随浏览时长无界增长（每条被展开/点赞的评论各留一条）；
        //   ② rpid 与视频无关但**可能撞车**——上个视频的 `expanded_comments`
        //      会让新视频里同 rpid 的评论莫名处于展开态；
        //      `comment_like_overrides` 里的旧 `(liked, count)` 会把新视频
        //      同 rpid 评论的点赞按钮画成"已赞 + 旧计数"。
        // （`comment_like_rollback` / `comment_like_inflight` 是同一笔账的
        // 失败回滚与去重位，必须与 overrides 同生共死。）
        self.expanded_comments.clear();
        self.comment_like_overrides.clear();
        self.comment_like_rollback.clear();
        self.comment_like_inflight.clear();
        // 诊断快照行也清一笔：新视频的 1s `SetDiagNet` 到达前，浮动摘要会拿
        // 旧视频的 `content_length`/速度/预取计数当成本视频的（定长，纯正确性）。
        self.diag_net = NetworkDiag::default();
        // 停止旧媒体
        if let Ok(mut guard) = self.player.try_borrow_mut()
            && let Some(p) = guard.as_mut()
        {
            p.stop();
        }
    }

    /// 详情加载失败后用户点"重试"：**重新拉详情**。
    ///
    /// 为什么不"只重新 open 一次"：失败可能来自 bvid 无效 / view 接口风控 /
    /// 网络超时（此时详情压根没拿到，没有 URL 可用），也可能是详情里的直链早已
    /// 过期（签名 deadline / CDN 换源）。重拉详情是唯一能同时覆盖这些情况的动作
    /// ——复用旧 URL 只会让用户点多少次失败多少次（同 live.rs `Retry` 的理由）。
    fn retry_detail(&mut self, cx: &ComponentContext<Self>) {
        diag(format!("[detail] 用户重试 bvid={}", self.bvid));
        self.detail_error = false;
        self.detail_state = ReqState::Idle;
        self.load_detail(cx);
    }

    /// 拉取当前 bvid 的详情（含 DASH 双流地址）。
    ///
    /// 详情 fire 闭包在后台线程执行，只允许捕获 Send 数据（Arc<Mutex>），
    /// UI 状态重置由调用方在本函数之前完成（UI 线程）。
    fn load_detail(&mut self, cx: &ComponentContext<Self>) {
        // 清空前保存旧视频进度（此刻播放器尚未被重置 effect stop，位置准确）
        // ——进度只在关窗 cleanup 保存的话，切换后 detail 即被清空会丢进度。
        {
            let d = self.detail.lock().unwrap().clone();
            if let Some(d) = d
                && let Ok(pguard) = self.player.try_borrow()
            {
                let pos = pguard.as_ref().map(|p| p.position()).unwrap_or(0.0);
                if pos > 10.0 {
                    save_progress(&d.bvid, pos);
                }
            }
        }
        // **切换生效帧先清旧详情**：否则下游（open/进度恢复/字幕/空降助手）
        // 会全部拿旧视频的数据跑（"点了相关视频、标题换了还是上一个在播"根因）。
        *self.detail.lock().unwrap() = None;
        *self.expected_bvid.lock().unwrap() = self.bvid.clone();
        self.detail_error = false;
        self.detail_state = ReqState::loading();
        // 偏好画质（PiliPlus defaultVideoQa 策略）：拉流直接按偏好档请求，
        // 一次选定——不做"先最高再降档"的二次切换（切档=重开流=跳回开头）。
        let prefer_qn = playback::load();
        // 自动模式标志**随每次开视频从设置偏好重新同步**：设置页是唯一权威
        // （用户定规——选固定档绝不自动降级）。窗口内画质菜单的选择仍可临时
        // 覆盖（不回写设置页）。
        self.auto_qn.set(playback::is_auto());
        let detail = self.detail.clone();
        let expected = self.expected_bvid.clone();
        let bvid = self.bvid.clone();
        diag(format!("[detail] 开始拉取 bvid={bvid}"));
        cx.spawn_background(move |_| match api::video::video_detail(&bvid, prefer_qn) {
            Ok(d) => {
                // 陈旧响应丢弃：写回时若期望 bvid 已变（期间又点了别的视频），
                // 本次结果覆盖上去就是新一轮错位，直接扔掉。
                if *expected.lock().unwrap() != bvid {
                    diag(format!(
                        "[detail] 丢弃陈旧响应 bvid={bvid}（当前期望 {}）",
                        expected.lock().unwrap()
                    ));
                    return PlayerMsg::DetailDone(Err("陈旧响应".to_string()));
                }
                *detail.lock().unwrap() = Some(Arc::new(d));
                PlayerMsg::DetailDone(Ok(()))
            }
            Err(e) => PlayerMsg::DetailDone(Err(e)),
        });
    }

    /// 详情加载完成 → 同步 UI 状态 + 启动所有下游拉取。
    fn on_detail_done(&mut self, result: Res<()>, cx: &ComponentContext<Self>) {
        match result {
            Ok(()) => {
                // 纵深防御：详情必须对应当前 bvid（陈旧响应已被 load_detail 丢弃，
                // 但 DetailDone 可能晚于新 bvid 的 reset 到达）。
                let matches = self
                    .detail
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|d| d.bvid == self.bvid)
                    .unwrap_or(false);
                if !matches {
                    // **必须打日志**：这个 `return` 会把**所有**下游拉取一起跳过
                    // （雪碧图计划 / 相关视频 / 投币明细 / 弹幕时间线…）。静默返回
                    // 时症状是"一堆功能同时不工作、但日志里什么都没有"，极难定位。
                    diag(format!(
                        "[detail] bvid 不匹配（详情={} 当前={}）：跳过后续拉取（雪碧图/相关/弹幕等都不会拉）",
                        self.detail
                            .lock()
                            .unwrap()
                            .as_ref()
                            .map(|d| d.bvid.as_str())
                            .unwrap_or("<none>"),
                        self.bvid
                    ));
                    return;
                }
                self.detail_state = req_ok();
                // **权威时长在这里播种**（2026-10-05 补）。
                //
                // 为什么必须在这里：首次加载与每次换片的 playurl 是在
                // `api::video` 的详情聚合里拉的，那条路径不派发 `StreamReady`
                // （只有换画质 / 换分P 派发）。所以如果这里不播种，
                // `api_duration` 在最常见的两种场景下永远是 `None` → 时长只靠
                // 内核探针 → 探针处于实测模式 A/C 时全程报 0 → `maximum = 0`
                // → 进度条死在最左、拖不动、显示 `--:--`（用户实��）。
                //
                // 播种放在 `maybe_open` 之前：`maybe_open` 之后的第一个 tick 就要
                // 用量程画滑块，晚一步就会闪一帧"未知"。
                {
                    let g = self.detail.lock().unwrap();
                    let d = g.as_ref().expect("checked");
                    self.seed_api_duration(Self::pick_duration_secs(d));
                }
                // 恢复上次播放进度（若保存过且未接近片尾）
                let (saved_addr, saved_server, dur) = {
                    let g = self.detail.lock().unwrap();
                    let d = g.as_ref().expect("checked");
                    let saved =
                        load_progress(&d.bvid).max(d.server_progress_secs.unwrap_or(0) as f64);
                    let dur = Self::pick_duration_secs(d).unwrap_or(f64::MAX);
                    (saved, d.server_progress_secs.unwrap_or(0), dur)
                };
                let _ = saved_server;
                if saved_addr > 10.0 && saved_addr < dur - 30.0 {
                    self.resume_pos.set(saved_addr);
                }
                self.kick_detail_dependent(cx);
                self.kick_account_queries(cx);
                // 画面预览：详情就绪后后台拉雪碧图计划（失败降级，不重试）
                self.fetch_sprite_plan(cx);
                // 收藏夹**预拉**：收藏面板改用原生 `Flyout` 后没有"打开"事件可挂
                // 请求（旧实现在按钮 `on_click` 里触发），改成这里预拉一次 ——
                // 用户点开收藏时直接有内容，而不是先转圈。收藏夹是登录用户的小
                // 集合，一次预拉代价很低。
                self.load_fav_folders(cx);
                diag("[detail] 就绪 → open");
                self.maybe_open(cx);
            }
            Err(e) => {
                if e == "陈旧响应" {
                    return;
                }
                self.detail_error = true;
                self.detail_state = ReqState::Error(e);
            }
        }
    }

    /// 切换视频（相关视频 / 结束横幅 / 合集 / 分P 列表点击）。
    fn switch_bvid(&mut self, bvid: String, cx: &ComponentContext<Self>) {
        // 定位用（2026-10-18）：结束推荐卡片"点了没反应"必须能区分
        // 「消息根本没到」与「到了但没切」—— 这两行日志是下一次实测唯一的判据。
        diag(format!("[switch] switch_bvid: {} -> {bvid}", self.bvid));
        if bvid == self.bvid {
            diag("[switch] 同一 bvid，忽略本次切换");
            return;
        }
        // **必须在 reset 之前存进度**：`reset_for_new_bvid` 内部会 `p.stop()`，
        // 而 `load_detail` 的"切前存进度"读的是那次 stop 之后的 `position()`
        // ——恒为 0，那段保存实际是死代码：**暂停中切视频会整段丢进度**
        // （5s 心跳只在 playing 时写，暂停期间没有任何兜底）。
        self.save_progress_now();
        self.bvid = bvid;
        self.reset_for_new_bvid();
        // ⚠️ **必须复位"播放结束"态**（2026-10-18 修：结束推荐卡片点不动）。
        //
        // 注释里一直写着"「复位结束态」由 `switch_bvid` 内的 `ended = false` 承担"，
        // 但**那行代码根本不存在**，`reset_for_new_bvid` 里也没有。后果：播完后点
        // 推荐卡片，bvid 确实换成了新视频、`load_detail` 也跑了，可 `ended` 还是
        // true → `overlay_content` 继续渲染结束横幅，把新画面整个盖住 —— 用户看到
        // 的就是"这 4 格点不动 / 点了没反应"。
        self.ended = false;
        self.load_detail(cx);
    }

    /// 保存当前视频进度（切视频前调用；读播放器实时位置 = 权威值）。
    ///
    /// 阈值与轮询心跳/关窗保存一致（>10s 才有保存价值）。`try_borrow` 防闪退
    /// （本文件统一约定）：借不到播放器就跳过本次保存，绝不 panic。
    fn save_progress_now(&self) {
        let Some((bvid, pos)) = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| d.bvid.clone())
            .zip(
                self.player
                    .try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|p| p.position()).filter(|pos| *pos > 10.0)),
            )
        else {
            return;
        };
        save_progress(&bvid, pos);
        diag(format!("[progress] 切视频前保存 {bvid} @{pos:.1}s"));
    }

    /// 详情就绪后的下游拉取（与原 hooks 区各 effect 的依赖一致）：
    /// 子标题轨道 / 空降助手片段 / 弹幕时间线 / 评论区 / URL 预探测 /
    /// 多源候选预热。
    fn kick_detail_dependent(&mut self, cx: &ComponentContext<Self>) {
        self.probe_play_url(cx);
        self.fetch_subtitle_tracks(cx);
        self.fetch_sb_segments(cx);
        self.fetch_danmaku(cx);
        self.fetch_comments(cx);
        self.kick_route_prepare(cx);
    }

    /// 详情就绪后查询账号互动状态（点赞/投币/收藏）与 UP 关注状态。
    fn kick_account_queries(&mut self, cx: &ComponentContext<Self>) {
        let Some(bvid) = self.detail.lock().unwrap().as_ref().map(|d| d.bvid.clone()) else {
            return;
        };
        if bvid.is_empty() {
            return;
        }
        self.rel_state = ReqState::loading();
        let rel_bvid = bvid.clone();
        cx.spawn_background(move |_| match video_relation(&rel_bvid) {
            Ok(v) => {
                PlayerMsg::RelationDone(rel_bvid.clone(), Ok((v.like, v.coin > 0, v.favorite)))
            }
                Err(e) => {
                    diag(format!("[relation] 互动状态查询失败: {e}"));
                    PlayerMsg::RelationDone(rel_bvid.clone(), Err(e))
                }
        });
        let Some(fid) = self.detail.lock().unwrap().as_ref().map(|d| d.up_mid) else {
            return;
        };
        if fid == 0 {
            return;
        }
        self.query_follow(fid, cx);
    }

    /// 后台拉取弹幕（**含合并**）并写入 Arc 槽（UI 线程消费）。
    ///
    /// 合并发生在**这个后台线程**里：`danmaku_fetch` 内部是"网络 + 解析 + 合并"
    /// 一条链，合并（`core::danmaku_merge`）要对每条弹幕与同窗口内的簇首做
    /// 归一化 / 字符频次距离 / 2-gram 余弦比较，量级见该模块的时间窗聚类说明；
    /// 放到 UI 线程就是"每开一个视频卡一次界面"，所以整条链必须留在这里。
    fn fetch_danmaku(&mut self, cx: &ComponentContext<Self>) {
        let Some((cid, bvid)) = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| (d.current_cid, d.bvid.clone()))
        else {
            return;
        };
        self.danmaku_state = ReqState::loading();
        let dm = self.danmaku.clone();
        let raw_slot = self.danmaku_raw.clone();
        let stats_slot = self.danmaku_merge_slot.clone();
        let expected = self.expected_bvid.clone();
        // 设置在后台线程读（读盘 + JSON 解析不进 UI 线程，与拉取同一条链）；
        // 版本号在这里记下，`poll_tick` 据此判断"用户是否改过合并设置"。
        let settings = load_merge();
        self.danmaku_merge_rev.set(merge_rev());
        // 规则版本号也记一笔（与上面完全对称）：本次拉取带的是**刚读的**合并参数，
        // 而样式里有另一条路径（`poll_tick` 的规则版本比对）。用户上一步刚点过
        // 「应用」时才可能出现一次差异，这里对齐后 `poll_tick` 就不会在切换视频的
        // 同一轮里多发一次重读盘——正确性不依赖它（重载幂等），纯粹是省一次无谓
        // 的读盘 + 一次内核重下发。
        self.danmaku_rule_rev
            .set(block_words_rev());
        cx.spawn_background(move |_| {
            let params = settings.enabled.then(|| settings.to_params());
            match api::video::danmaku_fetch(cid, params.as_ref()) {
                Ok(feed) => {
                    // 陈旧响应丢弃：期间已切别的视频，旧弹幕喂进去会错屏
                    if *expected.lock().unwrap() != bvid {
                        return PlayerMsg::DanmakuDone(Err("陈旧响应".to_string()));
                    }
                    // 统计先落日志：界面没看到时它是唯一可回捞的证据
                    // （`%TEMP%\bili-rs-diag.log` 的 `[danmaku-merge]` 行）
                    diag(format!("[danmaku-merge] {}", feed.stats.log_line()));
                    // 原始条目留档：设置变化时要靠它重算（不重新联网）
                    *raw_slot.lock().unwrap() = Some(Arc::new(feed.raw));
                    *stats_slot.lock().unwrap() = Some(feed.stats);
                    *dm.lock().unwrap() = Some(feed.timeline);
                    // 弹幕加载通常在播放开始前完成，进度本就为 0；**必须保留
                    // prev 状态**（播放中弹幕加载完成时用 Default 重建会把
                    // position 重置为 0 → 之后切画质/降档 resume 读到 0 → 新流
                    // 从 0 播）。此处只置 danmaku_on。
                    PlayerMsg::DanmakuDone(Ok(()))
                }
                Err(e) => PlayerMsg::DanmakuDone(Err(e)),
            }
        });
    }

    /// 合并设置变更后，用**已在内存里的原始弹幕**重新合并并重新喂给内核
    /// （"改完设置立刻生效"的实现；没有原始条目时留待下次拉取带新设置走）。
    ///
    /// 触发点：`poll_tick` 发现 `prefs::danmaku::merge_rev()` 前进。整条链路仍在
    /// 后台线程：`danmaku_build`（纯 CPU）→ Arc 槽 → `DanmakuDone` 回 UI 线程补喂。
    fn refeed_danmaku(&mut self, cx: &ComponentContext<Self>) {
        // 版本号先记下：无论这次能不能重算（比如还没拉到弹幕），都不该在
        // 每一轮轮询里重复尝试。
        self.danmaku_merge_rev.set(merge_rev());
        // 克隆的是 **Arc 指针**（O(1) 引用计数递增），不是整份弹幕：热门视频
        // 10 万条深拷贝一次 ≈20MB 瞬时 + UI 线程停顿。后台任务只读引用，
        // 与本函数返回后 UI 线程继续跑互不影响。
        let Some(raw) = self.danmaku_raw.lock().unwrap().clone() else {
            return;
        };
        let bvid = self.expected_bvid.lock().unwrap().clone();
        let dm = self.danmaku.clone();
        let stats_slot = self.danmaku_merge_slot.clone();
        let expected = self.expected_bvid.clone();
        let settings = load_merge();
        cx.spawn_background(move |_| {
            let params = settings.enabled.then(|| settings.to_params());
            match api::video::danmaku_build(&raw, params.as_ref()) {
                Ok((timeline, stats)) => {
                    if *expected.lock().unwrap() != bvid {
                        return PlayerMsg::DanmakuDone(Err("陈旧响应".to_string()));
                    }
                    diag(format!(
                        "[danmaku-merge] 设置变更后重算：{}",
                        stats.log_line()
                    ));
                    *stats_slot.lock().unwrap() = Some(stats);
                    *dm.lock().unwrap() = Some(timeline);
                    PlayerMsg::DanmakuDone(Ok(()))
                }
                Err(e) => PlayerMsg::DanmakuDone(Err(e)),
            }
        });
    }

    /// 把已拉到的弹幕时间线喂给 Erika（UI 线程）。
    fn feed_danmaku(&mut self) {
        // 借用必须**先拿到再 take 时间线**：旧实现先 `take()` 再 `try_borrow_mut()`，
        // 借用冲突时时间线既没喂进内核、槽里也没了（没有任何路径会重新拉取）
        // → 整段视频一条弹幕都没有。现在冲突就直接返回，时间线原样留在槽里，
        // 下一次 `DanmakuDone`/`ensure_player_created` 补喂时照常取用。
        let Ok(mut guard) = self.player.try_borrow_mut() else {
            diag("[danmaku] 喂入跳过（player 正被借用，时间线留在槽内）");
            return;
        };
        // 播放器内核还没创建：留槽给 `ensure_player_created` 补喂。
        let Some(p) = guard.as_mut() else {
            return;
        };
        let Some(timeline) = self.danmaku.lock().unwrap().take() else {
            return;
        };
        p.set_danmaku_timeline(timeline);
        // 对齐内核的弹幕开关：**幂等兜底**，不是"timeline 会重置 enabled"。
        // `set_danmaku_timeline` → Erika `sync_danmaku_engine_timeline` 只替换轨与
        // 时间线、invalidate 当前计划，完全不碰 `config`（enabled 在 config 里），
        // 所以喂时间线本身不会把关掉的弹幕又打开。这里重放一次用户偏好的真实
        // 原因：时间线往往在开关被点**之后**才到（拉取是异步的），而那次
        // `SetDanmakuOn` 若撞上渲染期的 `try_borrow_mut` 占用就被丢掉，用户不会
        // 再点第二次——同一套兜底理由见 `Player::sync_danmaku_enabled`。
        // 内核值已一致时，`set_danmaku_enabled` 走到 `apply_config` 返回
        // `Unchanged`，只剩一次 config 读取。
        p.set_danmaku_enabled(self.danmaku_enabled.get());
        self.play_state.danmaku_on = self.danmaku_enabled.get();
    }

    /// 后台预探测播放地址（HEAD，写 Arc 槽；仅诊断参考，不再参与选源）。
    fn probe_play_url(&mut self, cx: &ComponentContext<Self>) {
        let Some(url) = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|d| d.dash_video_url.clone())
        else {
            return;
        };
        let probe = self.url_probe.clone();
        let url2 = url.clone();
        cx.spawn_background(move |_| {
            let ok = api::video::probe_url(&url2).is_ok();
            *probe.lock().unwrap() = Some((url2, ok));
            PlayerMsg::ProbeDone(ok)
        });
    }

    /// 后台拉取字幕轨道列表（PiliPlus 式：登录播放信息接口 / 未登录 dmView）。
    fn fetch_subtitle_tracks(&mut self, cx: &ComponentContext<Self>) {
        let Some((bvid, cid)) = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| (d.bvid.clone(), d.current_cid))
        else {
            return;
        };
        let tracks = self.subtitle_tracks.clone();
        let expected = self.expected_bvid.clone();
        // HookRef(!Send) 的时代结束：这里直接写 Arc<Mutex> 槽，渲染读得到。
        self.subtitle_idx.set(0);
        tracks.lock().unwrap().clear();
        // 作用域取消的后台任务（替代裸 `std::thread::spawn`）：关窗即不再回写。
        cx.spawn_background(move |_| {
            match api::video::subtitle_tracks(&bvid, cid) {
                Ok(list) => {
                    // 陈旧响应丢弃：期间已切别的视频，旧字幕列表会残留到新视频
                    if *expected.lock().unwrap() != bvid {
                        return PlayerMsg::Noop;
                    }
                    diag(format!("[subtitle] 轨道 {} 条", list.len()));
                    *tracks.lock().unwrap() = list;
                }
                Err(e) => diag(format!("[subtitle] 拉取失败: {e}")),
            }
            PlayerMsg::Noop
        });
    }

    // ── 进度条画面预览（videoshot 雪碧图，任务 ②） ──

    /// 详情就绪后后台拉取雪碧图计划（`videoshot` 未登录可用）。
    ///
    /// 失败 / 无预览 → `SpritePlanReady(None)` 降级（气泡纯时间），**不重试**：
    /// "该视频没有预览"是恒定的稿件属性，重试只会白费流量。
    fn fetch_sprite_plan(&mut self, cx: &ComponentContext<Self>) {
        let Some((bvid, cid)) = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| (d.bvid.clone(), d.current_cid))
        else {
            // 详情还没就绪（`current_cid` 尚未填充）。**必须打日志**：这是"没发起"
            // 与"发起了但失败"的分界点，两种情况静默处理时在日志里长得一模一样。
            diag("[viewpoint] 请求计划时 detail 未就绪，跳过（不重试）");
            return;
        };
        if cid == 0 {
            diag("[viewpoint] 请求计划时 current_cid=0，跳过（不重试）");
            return;
        }
        let expected = self.expected_bvid.clone();
        // 视频总时长（秒）：只用于**接口没给 `index` 时**合成兜底时间轴
        // （见 `SpritePlan::synthesize_index`）。取当前分P 的时长，与弹幕
        // 链路用 `current_cid` 的口径一致。
        let duration_secs = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| {
                d.pages
                    .iter()
                    .find(|p| p.cid == d.current_cid)
                    .or_else(|| d.pages.first())
                    .map(|p| p.duration_secs as f64)
                    .unwrap_or(0.0)
            })
            .unwrap_or(0.0);
        // **发起时就打一条**。此前只在"成功拿到 plan"和"失败"两条路径打日志，
        // 于是最常见的失效形态——`fetch_sprite_plan` 因为 `detail` / `current_cid`
        // 还没就绪而**在函数开头就 return 了**——在日志里一条痕迹都没有，看起来
        // 就像"雪碧图接口没返回"。有了这条，"完全没日志"就等于"没发起"，两者
        // 一眼可分。
        diag(format!(
            "[viewpoint] 请求计划 bvid={bvid} cid={cid}"
        ));
        cx.spawn_background(move |_| {
            match api::video::videoshot(&bvid, cid) {
                Ok(shot) => {
                    // 陈旧响应丢弃：期间已切别的视频（与新视频的 plan 尺寸无关）
                    if *expected.lock().unwrap() != bvid {
                        return PlayerMsg::Noop;
                    }
                    let mut plan = SpritePlan {
                        img_x_len: shot.img_x_len as usize,
                        img_y_len: shot.img_y_len as usize,
                        img_x_size: shot.img_x_size as usize,
                        img_y_size: shot.img_y_size as usize,
                        images: shot
                            .image
                            .iter()
                            .map(|u| api::video::absolutize_image_url(u))
                            .collect(),
                        index: shot.index,
                        // 整页降采样参数：9/22 之后 `SpritePlan` 多了这个字段，
                        // 用来把「URL 上要 CDN 缩到多大」与「格子实际多大」绑定在
                        // 一起（只改一侧会让裁切矩形与解码图尺寸失配，整批丢弃）。
                        // 这里先置 `None` = 按原图下载、原尺寸裁切，是**正确**的保守
                        // 取值；降采样由下面显式调用 `downsample_page` 打开。
                        cdn_page_size: None,
                    };
                    // ⚠️ **接口可能不给 `index`**（实测同一 App 在不同稿件上分别
                    // 拿到过 181 点和 **0 点**）。没有它就无法把"秒"映射到"格"，
                    // `frame_index_at` 恒 `None` → 预览链一次都不触发 → 用户只
                    // 看得到时间文字。缺索引时按视频时长均分一份兜底。
                    let synthesized = plan.synthesize_index(duration_secs);
                    if synthesized {
                        diag(format!(
                            "[viewpoint] 接口未返回采样点，按时长 {:.1}s / {} 格均分兜底",
                            duration_secs,
                            plan.total_frames()
                        ));
                    }
                    // 整页降采样（改格子尺寸 + 记录 CDN 缩放参数，两者必须同时
                    // 生效，见 `core::sprite::downsample_page`）。大规格雪碧图
                    // 4800×2700 的解码峰值 38.9MB → 约 9.7MB。
                    let (ow, oh) = plan.page_size();
                    let scaled = downsample_page(&mut plan);
                    diag(format!(
                        "[viewpoint] 计划就绪：{} 页 {}×{} 格/页，每格 {}×{}，共 {} 帧 · 采样 {} 点{}",
                        plan.images.len(),
                        plan.img_x_len,
                        plan.img_y_len,
                        plan.img_x_size,
                        plan.img_y_size,
                        plan.total_frames(),
                        plan.index.len(),
                        if scaled {
                            format!("（整页降采样 {ow}×{oh} → {:?}）", plan.cdn_page_size)
                        } else {
                            String::new()
                        }
                    ));
                    PlayerMsg::SpritePlanReady(Some(Arc::new(plan)))
                }
                Err(e) => {
                    diag(format!("[viewpoint] 不可用 code={e}（不重试）"));
                    PlayerMsg::SpritePlanReady(None)
                }
            }
        });
    }

    /// `SpritePlanReady` 落状态；若用户正悬停/拖动，立即按当前目标试解码一格
    ///（计划到达晚于拖动起点时不用等下一次指针事件）。
    fn on_sprite_plan_ready(&mut self, plan: Option<Arc<SpritePlan>>, cx: &ComponentContext<Self>) {
        self.sprite_plan = plan;
        if let Some(secs) = self.current_sprite_target_secs() {
            self.on_sprite_target(secs, cx);
        }
    }

    /// 当前"指针目标时间"（秒）：拖动窗口内 = 拖拽值；仅悬停 = 指针换算；
    /// 都不是 → `None`（不触发解码，静候下一次事件）。
    fn current_sprite_target_secs(&self) -> Option<f64> {
        if now_ms().saturating_sub(self.last_value_at.get()) < 600 {
            return Some(self.drag_tip_ms as f64 / 1000.0);
        }
        if let Some(x) = self.slider_hover_pos {
            return hover_secs_at(x, self.slider_width.get(), self.play_state.duration);
        }
        None
    }

    /// 按"目标秒"推进画面预览：换算目标格 → LRU 命中即止；未命中且无在飞
    /// 解码 → 后台线程 下载页字节（页缓存 3 页兜底）→ 切片 PNG → 消息回投。
    ///
    /// 全部在 update 里调用（UI 线程）：`fetch_image_bytes` + `slice_sprite_frame`
    /// 的 CPU/网络工作在后台，气泡显示不阻塞拖动与 seek。
    fn on_sprite_target(&mut self, secs: f64, cx: &ComponentContext<Self>) {
        let Some(plan) = self.sprite_plan.clone() else {
            return; // 计划未就绪 / 无预览：不动
        };
        let Some((frame, page, x, y)) = sprite_target(Some(plan.as_ref()), secs) else {
            return;
        };
        // 目标格变化才动作：来回拖同一格不重复发起请求（解码去重第二道闸）
        if self.sprite_target_frame == Some((page, frame)) {
            return;
        }
        self.sprite_target_frame = Some((page, frame));
        // LRU 命中：直接跳过（渲染期会从缓存取帧显示）
        if self.sprite_frames.borrow_mut().get((page, frame)).is_some() {
            return;
        }
        if self.sprite_decode_busy {
            return; // 前一次在飞：等它回来（`SpriteFramesReady` 会按最新目标续跑）
        }
        self.sprite_decode_busy = true;
        self.sprite_decode_started_at = Some(now_ms());
        // 页字节缓存（同页跨格拖动不重复下载）：命中 → Arc 零拷贝进后台
        let page_bytes: Option<Arc<[u8]>> = {
            let pages = self.sprite_pages.lock().unwrap();
            pages.iter().find(|(p, _)| *p == page).map(|(_, b)| b.clone())
        };
        // 下载 URL 走 plan 记录的 CDN 缩放参数（降采样时；未降采样则原样）。
        // 与裁切用的 `img_x_size`/`img_y_size` 同源，见 `core::sprite`。
        let url = sprite_page_url(&plan, page).unwrap_or_default();
        let plan_send = plan; // `Arc<SpritePlan>` 本身 Send：后台任务零拷贝共享同一份计划
        let pages_slot = self.sprite_pages.clone();
        // 单次要切的目标格：新版 `slice_sprite_frames` 是**批量**接口
        // （`wanted: &[(frame, page, x, y)]`），一次解码顺带切出这一批里
        // 缓存未命中的那些，比逐格重复解码整页快一个量级。这里只传当前这
        // 一格，语义与旧的 `slice_sprite_frame` 完全一致。
        let wanted = [(frame, page, x, y)];
        cx.spawn_background(move |_| {
            let jpeg: Arc<[u8]> = match page_bytes {
                Some(b) => b,
                None => match api::video::fetch_image_bytes(&url) {
                    Ok(bytes) => {
                        let arc: Arc<[u8]> = Arc::from(bytes);
                        // 页字节入缓存（FIFO，上限 SPRITE_PAGE_CACHE_CAP 页）
                        let mut pages = pages_slot.lock().unwrap();
                        pages.retain(|(p, _)| *p != page);
                        pages.push((page, arc.clone()));
                        while pages.len() > SPRITE_PAGE_CACHE_CAP {
                            pages.remove(0);
                        }
                        arc
                    }
                    Err(e) => {
                        diag(format!("[viewpoint] 页下载失败: {e}"));
                        return PlayerMsg::SpriteFramesReady {
                            page,
                            frames: Vec::new(),
                        };
                    }
                },
            };
            // 批量切片：空批 = 失败（原因已由 `slice_sprite_frames` 打点），
            // 语义与旧单帧版的 `Err` 分支一致。
            let frames = slice_sprite_frames(&jpeg, &plan_send, &wanted);
            if frames.is_empty() {
                PlayerMsg::SpriteFramesReady {
                    page,
                    frames: Vec::new(),
                }
            } else {
                PlayerMsg::SpriteFramesReady { page, frames }
            }
        });
    }

    /// 后台拉取空降助手（SponsorBlock）片段（数据写 Arc 槽，poll 消费）。
    fn fetch_sb_segments(&mut self, cx: &ComponentContext<Self>) {
        if !enabled() {
            return;
        }
        let Some((bvid, cid)) = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| (d.bvid.clone(), Some(d.current_cid)))
        else {
            return;
        };
        let segs = self.sb_segments.clone();
        let expected = self.expected_bvid.clone();
        // **新片段到达前先清空旧片段**：fetch 是后台网络往返（慢网数秒到十几
        // 秒），期间旧视频/旧分P 的片段若留在容器里，poll 会按**上一个视频的
        // 时间点** seek 跳片（用户看到"莫名跳到某处"）。手动按钮的激活片段
        // 同理必须清。
        self.sb_segments.lock().unwrap().clear();
        *self.sb_manual.lock().unwrap() = None;
        // 作用域取消的后台任务（替代裸 `std::thread::spawn`）
        cx.spawn_background(move |_| {
            match fetch_segments(&bvid, cid) {
                Ok(list) => {
                    // 陈旧响应丢弃：期间已切别的视频，旧片段写回会按错时间点跳过
                    if *expected.lock().unwrap() != bvid {
                        return PlayerMsg::Noop;
                    }
                    diag(format!("[sb] 拉取到 {} 个片段", list.len()));
                    *segs.lock().unwrap() = list;
                }
                // 无片段（404）或失败：清空即可（不打扰播放）
                Err(_) => {
                    if *expected.lock().unwrap() == bvid {
                        *segs.lock().unwrap() = Vec::new();
                    }
                }
            }
            PlayerMsg::Noop
        });
    }

    /// 详情就绪后的**选路预热**（全部在后台线程）：把"开播前线路探测"和
    /// "候选链准备"一起踢出去，让用户点播放时 `peek_candidates` 直接命中。
    ///
    /// 与旧 `warm_cdn` 的区别（这是"方案 B"落地的关键一步）：旧实现后台预热的是
    /// `CANDIDATE_CACHE`，指望 `open_streams` 命中缓存以避免 UI 线程同步测速；
    /// 但实测"详情就绪 → open"只隔 ~170ms，而预热本身要 ~667ms——缓存**根本来不
    /// 及写进去**，每次开播照样在 UI 线程测速 667ms（界面整块空白就是它）。
    /// 现在 open 自己不再构建候选（候选链必须由后台线程备好），本函数做的是
    /// **提前量**：赶得上就是零等待，赶不上也只是让 open 等一轮后台准备——
    /// **UI 线程在任何情况下都不再被测速冻结**。同视频只预热一次。
    fn kick_route_prepare(&mut self, cx: &ComponentContext<Self>) {
        let bvid_now = self.bvid.clone();
        if *self.prepared_bvid.borrow() == bvid_now {
            return;
        }
        let Some((v, a)) = self.detail.lock().unwrap().as_ref().and_then(|d| {
            match (&d.dash_video_url, &d.dash_audio_url) {
                (Some(v), Some(a)) => Some((v.clone(), a.clone())),
                _ => None,
            }
        }) else {
            return;
        };
        *self.prepared_bvid.borrow_mut() = bvid_now;
        // 线路探测：后台线程 + 60s 冷却 + 幂等（重复调用免费）。**只在这里发起**，
        // 不在 open 路径上——排名赶在 open 提交前更新就用新排名开播，赶不上就供
        // 下一次开播（切档 / 自愈重开 / 下一个视频）使用。
        kick_seed_probe();
        // 候选链准备：同样在后台（`ensure_sources_prepared` 里 `spawn_background`），
        // 结果写进进程级候选缓存，open 时零成本取用。
        Self::ensure_sources_prepared(cx, &self.prep_inflight, &v, Some(&a));
    }

    /// 确保 `(video, audio)` 的候选链已在后台准备（**幂等**）。
    ///
    /// "这次开播已经等了多久"由 [`PlayerWindow::prep_wait_since`] 单独记——本函数
    /// 只负责"同一个键只起一条任务"（`maybe_open` 在 500ms poll 上反复执行，没有
    /// 这个键一次开播就会起 N 个后台任务重复测速、互相抢带宽）。
    ///
    /// 签名取 `slot`（而不是 `&mut self`）的原因：自愈分支调用它时正持有
    /// `self.player` 的 `RefMut`，再借整个 `self` 会被借用检查拒绝——只借
    /// `prep_inflight` 这一个字段就能共存。
    fn ensure_sources_prepared(
        cx: &ComponentContext<Self>,
        slot: &Rc<RefCell<Option<(String, u64)>>>,
        video: &str,
        audio: Option<&str>,
    ) {
        let key = prepared_key(video, audio);
        let now = wall_now_ms();
        {
            let mut guard = slot.borrow_mut();
            if let Some((k, _)) = guard.as_ref()
                && *k == key
            {
                return; // 同一个键已有任务在飞：不重复起
            }
            *guard = Some((key.clone(), now));
        }
        let (v, a) = (video.to_string(), audio.map(str::to_string));
        // 作用域取消的后台任务：关窗后没有必要继续跑（结果只是没写进缓存，
        // 代价是下次重算）。完成消息里带上键，用于清掉 in-flight 记账。
        cx.spawn_background(move |_| {
            let _ = prepare_candidates(&v, a.as_deref());
            PlayerMsg::SourcesReady(key)
        });
    }

    // ── 画质 / 分P 切换 ──

    /// 画质选择。**来源决定是否改写自动模式**（见模块级 [`QnSource`]）：
    /// - [`QnSource::Manual`]：`AUTO_QN` → 进自动模式（ABR 接管升降档，不立即
    ///   切流）；具体档位 → 退出自动、切流 + 记忆该档；
    /// - [`QnSource::Policy`]：policy 的自动升/降档 → 切流，但**自动模式保持原值**
    ///   （否则自动降一次档就把 ABR 自己关掉了）。
    fn switch_qn_request(&mut self, qn: u64, source: QnSource, cx: &ComponentContext<Self>) {
        // **唯一的 `auto_qn` 写入点**：决策在纯函数里（见 `auto_qn_after_request`）。
        // 不要在这里再写死 `set(false)`——那正是"自动降档后 ABR 静默停摆"的根因。
        if let Some(next) = auto_qn_after_request(qn, source) {
            self.auto_qn.set(next);
        }
        // 诊断：来源 + 自动模式去向一次说清。这类"策略自己把自己关掉"的缺陷
        // 应当能在日志里一眼看出（"来源=policy 自动 → 退出自动模式"即异常）。
        diag(format!(
            "[qn] 画质请求 qn={} 来源={} → {}",
            if qn == AUTO_QN {
                "自动".to_string()
            } else {
                qn.to_string()
            },
            match source {
                QnSource::Manual => "用户手动",
                QnSource::Policy => "policy 自动",
            },
            match auto_qn_after_request(qn, source) {
                Some(true) => "进入自动模式",
                Some(false) => "退出自动模式",
                None => "自动模式保持原值",
            }
        ));
        if qn == AUTO_QN {
            diag("[abr] 画质切为自动（ABR 接管升降档）");
            return;
        }
        self.switch_notice = Some("正在切换画质…".to_string());
        // 只借出当前画质与 cid（一次加锁）：画质未变即早退
        let snapshot = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| (d.current_qn, d.cid));
        let Some((current_qn, d_cid)) = snapshot else {
            // **detail 未就绪时要把过渡提示收回去**：`switch_notice` 是渲染期的
            // "正在切换画质…"浮层，早退却不清它 → 浮层**永久挂屏**（用户看到的
            // 是一直在"正在切换画质…"而画面毫无变化）。旧注释还宣称
            // "`switch_qn` 归 0 = 无待处理切换"——那个字段只写不读，是假的；
            // 这里如实清掉唯一的可见残留。
            self.switch_notice = None;
            diag(format!(
                "[switch] 详情未就绪，画质切换 {qn} 已取消（避免残留过渡提示）"
            ));
            return;
        };
        if current_qn == qn {
            self.switch_notice = None;
            return;
        }
        // 记录切换前播放位置 + 播放状态：重开后 seek 回原位置、保持播放/暂停
        //（否则重开从头播 + 画面跳回开头，就是用户看到的"切画质鬼畜"）。
        // 位置**直接从播放器取**（权威值）：连环降档时轮询快照可能还是上一次
        // 重开尚未恢复位置时的 0。
        let live_position = self
            .player
            .try_borrow()
            .ok()
            .and_then(|guard| guard.as_ref().map(|p| p.position()));
        let resume = match live_position {
            Some(pos) if pos > 1.0 => pos,
            _ if self.play_state.position > 1.0 => self.play_state.position,
            _ => 0.0,
        };
        self.resume_pos.set(resume);
        diag(format!(
            "[switch] qn→{qn} 续播位={resume:.1}s（live={live_position:?} 快照={:.1}）",
            self.play_state.position
        ));
        self.switch_playing.set(Some(self.play_state.is_playing));
        self.opened_once.set(false); // 新地址 → 重新 open
        let detail = self.detail.clone();
        let bvid = self.bvid.clone();
        let cid = if self.switch_page != 0 {
            self.switch_page
        } else {
            d_cid
        };
        cx.spawn_background(move |_| {
            match api::video::play_stream_for_qn(&bvid, cid, qn) {
                Ok(stream) => {
                    update_detail_slot(&detail, |model| {
                        model.dash_video_url = stream.dash_video;
                        model.dash_audio_url = stream.dash_audio;
                        model.alt_video_url = stream.alt_video_url;
                        model.alt_audio_url = stream.alt_audio_url;
                        model.current_qn = stream.actual_qn;
                        // 控制栏编码按钮 / 诊断窗要读"这次实际拿到的是哪条流"。
                        // 必须写**实际选中的** codec，不是用户偏好 —— 两者可能
                        // 不同（B 站没给 HEVC 流时会退回 AVC）。
                        model.current_codec = stream.codec;
                        model.current_codec_name = stream.codec_name.clone();
                        model.current_bandwidth = stream.video_bandwidth;
                    });
                    // 画质记忆（手动切换与自动降档都走这里）：持久化实际生效
                    // 画质，下次打开视频默认应用。服务端可能降级（actual_qn <
                    // qn），存生效值而非请求值。
                    if stream.actual_qn > 0 {
                        save_last_qn(stream.actual_qn);
                    }
                    PlayerMsg::StreamReady(stream.duration_secs)
                }
                Err(e) => PlayerMsg::StreamFailed(e),
            }
        });
    }

    /// **编码切换**（控制栏按钮 / 设置页默认都落到这里）。
    ///
    /// 与 [`Self::switch_qn_request`] 是同一条流程：重拉 playurl → 记位置 →
    /// 重建流 → Ready 后 seek 回位。区别只在重拉时写进偏好的是编码而非画质，
    /// 而请求的 `qn` 沿用**当前实际画质**（换编码不该顺带把画质也改了）。
    ///
    /// 三条要点：
    /// 1. **写全局偏好**：设页开关的语义是"下次打开默认用哪个编码"，控制栏是
    ///    "这一次也换成它" —— 两者写同一份，用户不需要维护两套状态。
    /// 2. **可能拿不到想要的编码**：B 站不是每支视频都同时给三条流（老视频常常
    ///    只有 AVC）。这时选流逻辑会退回兼容序的第一条，**实际拿到的不是用户
    ///    要的那条**。所以回填后要核对一次，不一致就记诊断 —— 否则按钮文案显示
    ///    "HEVC" 而实际在播 AVC，用户无从察觉（这与画质菜单"显示 1080P+、点了
    ///    回落"的症状同类，绝不能静默）。
    /// 3. **画质不动**：`qn` 用 `detail.current_qn`（实际生效档），不是用户偏好档。
    fn switch_codec_request(&mut self, codec: crate::model::Codec, cx: &ComponentContext<Self>) {
        // **只取需要的三个标量，不整份克隆详情模型**（同 `switch_qn_request`
        // 与 `maybe_open` 的既有做法，见那两处的注释）。
        // `VideoDetailModel` 含 related（20~40 项 × 6 String）、pages、tags、
        // qualities、collection.videos、desc/cover/up_face —— 一次深拷贝就是
        // 上百次堆分配、几十~几百 KB，而这里只用到 `current_codec` /
        // `current_cid` / `current_qn`。本函数在 UI 线程上跑（点编码按钮）。
        let (actual, detail_cid, detail_qn) = {
            let guard = self.detail.lock().unwrap();
            let Some(d) = guard.as_ref() else {
                diag("[codec] 详情未就绪，编码切换已取消（避免残留过渡提示）");
                self.switch_notice = None;
                return;
            };
            (d.current_codec, d.current_cid, d.current_qn)
        };
        // ★ **先落偏好，再判断要不要重拉流**（2026-10-06 审查）。
        //
        // 原顺序（早退在前、`set_codec` 在后）让菜单里的「· 偏好」标记成为死路：
        // 偏好是 HEVC 而该视频只给 AVC 时，菜单显示「AVC · 当前 / HEVC · 偏好」，
        // 用户点 AVC 想"就固定用 AVC" —— 早退发生，`set_codec` **根本没被调用**，
        // 偏好仍是 HEVC，标记纹丝不动，下一个视频又跳回 HEVC。
        //
        // 控制栏按钮与设置页写的是**同一份**偏好（这是有意的，见
        // `docs/research/README.md` §5.3），所以"点当前这条"也是一次有效的
        // 偏好变更，必须落盘。
        let changed = crate::prefs::playback::set_codec(codec);
        if actual == Some(codec) {
            // 已经在放这条流：不必重拉流。但**必须清提示**（同 `switch_qn_request`
            // 的理由：早退不清 → "正在切换…"浮层永久挂屏）。
            self.switch_notice = None;
            if changed {
                diag(format!("[codec] 已是当前编码，把默认偏好改为 {codec:?}"));
            }
            return;
        }
        self.switch_notice = Some(format!("正在切换到 {}…", codec.short_label()));
        let live_position = self
            .player
            .try_borrow()
            .ok()
            .and_then(|guard| guard.as_ref().map(|p| p.position()));
        let resume = match live_position {
            Some(pos) if pos > 1.0 => pos,
            _ if self.play_state.position > 1.0 => self.play_state.position,
            _ => 0.0,
        };
        self.resume_pos.set(resume);
        self.switch_playing.set(Some(self.play_state.is_playing));
        self.opened_once.set(false);
        let detail = self.detail.clone();
        let bvid = self.bvid.clone();
        let cid = if self.switch_page != 0 {
            self.switch_page
        } else {
            detail_cid
        };
        // 画质沿用当前**实际生效**档，换编码不该顺带改画质。
        let qn = detail_qn;
        diag(format!(
            "[codec] {actual:?} → {codec:?}（续播位={resume:.1}s，画质沿用 qn={qn}）"
        ));
        cx.spawn_background(move |_| {
            match api::video::play_stream_for_qn(&bvid, cid, qn) {
                Ok(stream) => {
                    update_detail_slot(&detail, |model| {
                        model.dash_video_url = stream.dash_video;
                        model.dash_audio_url = stream.dash_audio;
                        model.alt_video_url = stream.alt_video_url;
                        model.alt_audio_url = stream.alt_audio_url;
                        model.current_qn = stream.actual_qn;
                        model.current_codec = stream.codec;
                        model.current_codec_name = stream.codec_name.clone();
                        model.current_bandwidth = stream.video_bandwidth;
                    });
                    // 用户要的编码没下发 → 退回兼容序第一条。如实记一笔，别让
                    // 按钮显示 HEVC 而实际在播 AVC 却无人知晓。
                    if stream.codec != Some(codec) {
                        diag(format!(
                            "[codec] 请求 {codec:?}，服务端没给该编码，实际取到 {:?}（{}）",
                            stream.codec, stream.codec_name
                        ));
                    } else if changed {
                        diag(format!("[codec] 已切换到 {codec:?}"));
                    }
                    PlayerMsg::StreamReady(stream.duration_secs)
                }
                Err(e) => PlayerMsg::StreamFailed(e),
            }
        });
    }

    /// 分P 切换：拉新 cid 地址 → 更新 detail + 重新探测 + 重开。
    fn switch_page_request(&mut self, cid: u64, cx: &ComponentContext<Self>) {
        if cid == 0 {
            return;
        }
        self.switch_page = cid;
        let current_cid = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| d.current_cid);
        let Some(current_cid) = current_cid else {
            return;
        };
        if current_cid == cid {
            return; // 已切换
        }
        // 记录切换前播放位置 + 播放状态（同画质切换）
        self.resume_pos.set(if self.play_state.position > 1.0 {
            self.play_state.position
        } else {
            0.0
        });
        self.switch_playing.set(Some(self.play_state.is_playing));
        // 分P 切换 = 换一条流：清掉"最近有效位置"（新分P 首源失败时不能拿
        // 上一条流的进度续播）。
        self.last_good_pos_ms.store(0, Ordering::Relaxed);
        self.opened_once.set(false); // 新媒体 → 重新 open
        let detail = self.detail.clone();
        let probe = self.url_probe.clone();
        let bvid = self.bvid.clone();
        cx.spawn_background(move |_| {
            // 分P 切换沿用当前画质（详情页默认即该视频最高可用档）
            let qn = detail
                .lock()
                .unwrap()
                .as_ref()
                .map(|m| m.current_qn)
                .unwrap_or(120)
                .max(16);
            match api::video::play_stream_for_qn(&bvid, cid, qn) {
                Ok(stream) => {
                    update_detail_slot(&detail, |model| {
                        model.dash_video_url = stream.dash_video;
                        model.dash_audio_url = stream.dash_audio;
                        model.alt_video_url = stream.alt_video_url;
                        model.alt_audio_url = stream.alt_audio_url;
                        model.current_qn = stream.actual_qn;
                        model.current_cid = cid;
                        // 同上：记录实际选中的编码与声明码率。
                        model.current_codec = stream.codec;
                        model.current_codec_name = stream.codec_name.clone();
                        model.current_bandwidth = stream.video_bandwidth;
                    });
                    *probe.lock().unwrap() = None; // 重新探测
                    PlayerMsg::StreamReady(stream.duration_secs)
                }
                Err(e) => PlayerMsg::StreamFailed(e),
            }
        });
    }

    // ── 字幕 ──

    /// 字幕选择：0=关闭；≥1 → 后台下载正文转 VTT 写临时文件，存 pending，
    /// UI 轮询加载（跨线程只能走 Arc<Mutex>）。
    /// 应用字幕样式（写内核 + 持久化 + 落渲染状态）。
    ///
    /// `SetSubtitleStyle` 与样式面板的每个标量调节都走这一条路径：样式构造
    /// 只在 `update` 里发生（渲染期回调只排队标量 → `Callback` identity 稳定，
    /// 见 `PlayerMsg` 里那组样式消息的注释）。
    fn apply_subtitle_style(&mut self, style: SubtitleStyle) {
        if let Ok(mut guard) = self.player.try_borrow_mut()
            && let Some(p) = guard.as_mut()
        {
            p.apply_subtitle_style(&style);
        }
        save(&style);
        self.subtitle_style = style;
    }

    /// 应用弹幕样式（写内核 + 持久化 + 落渲染状态；同 `apply_subtitle_style`）。
    ///
    /// **只用来应用"外观"改动**（播放器弹幕面板的字号/透明度/描边/阴影）。落盘走
    /// [`crate::prefs::danmaku::save_with_ui_appearance`] 的读-改-写：同一份
    /// `danmaku_style.json` 还有第二个写者（设置页的「屏蔽规则」编辑框），拿内存快照
    /// 整份 `save()` 会把用户刚在设置页写下的 `block_words` 覆盖回旧值——现象就是
    /// "规则点了应用却没生效"。
    ///
    /// 落进三个读点的必须是**合并后的那一份**（含磁盘上的规则）：`danmaku_style_ref`
    /// 留着旧规则的话，`poll_tick` 每 500ms 拿它重下发给内核时又会把新规则顶掉。
    ///
    /// 唯一会改规则的入口是 `apply_danmaku_rules_from_disk`（设置页那条链）。
    fn apply_danmaku_style(&mut self, style: DanmakuStyle) {
        // 规则版本前移 = 磁盘上的规则比本窗口内存里的新（设置页刚写过）。先刷新
        // 内存读点，再落盘——否则下面那次写盘还是会把新规则盖掉。
        if self.danmaku_rule_rev.get() < block_words_rev() {
            self.apply_danmaku_rules_from_disk();
        }
        let merged = save_with_ui_appearance(&style);
        *self.danmaku_style_ref.borrow_mut() = merged.clone();
        if let Ok(mut guard) = self.player.try_borrow_mut()
            && let Some(p) = guard.as_mut()
        {
            p.apply_danmaku_style(&merged);
        }
        self.danmaku_style = merged;
    }

    /// 设置页改了屏蔽规则（`prefs::danmaku::block_words_rev` 前进）→ 重读磁盘、
    /// 刷新本窗口的全部样式读点，并重下发给内核。
    ///
    /// 三个读点缺一不可（否则就是"规则生效了但界面显示旧规则"的数字骗人）：
    ///
    /// * `danmaku_style_ref`：`poll_tick` 每次 `apply_danmaku_style` 的取值来源；
    /// * `danmaku_style`：诊断浮窗「屏蔽规则」那行（`self.danmaku_style.rule_summary()`）
    ///   与弹幕面板渲染期快照的取值来源；
    /// * 内核本身：下面 `p.apply_danmaku_style` 这一跳，规则进
    ///   `DanmakuLayoutConfig::block_words` 后触发 `DanmakuConfigChange::Layout`
    ///   （`block_words` 不在 Erika 的 paint-only 字段表里），generation bump →
    ///   planner 作废在途请求 → 当前时间点的 plan 重新请求 → 重跑 `prepare`，
    ///   而 `dfm::prepare_layout` **每次都会 `set_block_words` 并对整段时间线重新
    ///   过滤**——所以改完规则是"整段重新过滤"，不是"只对新来的弹幕生效"。
    ///
    /// 版本号**先记下**再应用：应用过程里的任何一次落盘都不该再触发一轮重载。
    /// `save()` 只写盘、不动版本号唯一的所有者（`save_block_words` 才 `+1`），
    /// 所以本函数不会自激；即使将来有人改了那个约定，下一轮也只会多跑一次幂等的
    /// 重载，不会死循环。
    fn apply_danmaku_rules_from_disk(&mut self) {
        // 读**应用之前**的版本号：万一 `load()` 期间设置页又写了一次（版本号再前
        // 移），下一轮 `poll_tick` 仍会发现不一致并再应用一次；反过来若记下的是
        // 读完之后的版本号，那次更新就会被永久漏掉（直到用户再改一次）。
        let applied = block_words_rev();
        let style = danmaku::load();
        self.danmaku_rule_rev.set(applied);
        // 诊断浮窗那行 + 面板渲染期快照都读这个字段，必须与 ref 一起更新
        self.danmaku_style = style.clone();
        *self.danmaku_style_ref.borrow_mut() = style.clone();
        if let Ok(mut guard) = self.player.try_borrow_mut()
            && let Some(p) = guard.as_mut()
        {
            p.apply_danmaku_style(&style);
        }
        diag(format!(
            "[danmaku] 设置页规则变更已下发内核：{}",
            style.rule_summary()
        ));
    }

    fn subtitle_select(&mut self, sel: usize, cx: &ComponentContext<Self>) {
        self.subtitle_idx.set(sel);
        if sel == 0 {
            self.subtitle_track_id.set(None);
            if let Ok(mut guard) = self.player.try_borrow_mut()
                && let Some(p) = guard.as_mut()
            {
                p.disable_subtitle();
            }
            return;
        }
        let track = self
            .subtitle_tracks
            .lock()
            .unwrap()
            .get(sel - 1)
            .cloned();
        let Some(track) = track else { return };
        let pending = self.pending_subtitle.clone();
        // **后台下载走 `cx.spawn_background` 而不是裸 `std::thread::spawn`**：
        // 裸线程没有作用域取消，窗口关闭后仍会在后台跑完（并写 `pending` 槽——
        // 槽随组件一起被丢弃，写入无意义）。`spawn_background` 随组件作用域取消。
        cx.spawn_background(move |_| {
            match api::video::subtitle_vtt(&track.url) {
                Ok(vtt) => {
                    let path =
                        temp_dir().join(format!("bili-rs-sub-{}.vtt", track.id));
                    if let Err(e) = write(&path, vtt) {
                        diag(format!("[subtitle] 写临时文件失败: {e}"));
                        return PlayerMsg::Noop;
                    }
                    *pending.lock().unwrap() = Some((track.id, path.display().to_string()));
                    diag(format!("[subtitle] 已下载待应用: {}", path.display()));
                }
                Err(e) => diag(format!("[subtitle] 下载失败: {e}")),
            }
            PlayerMsg::Noop
        });
    }

    // ── 弹幕发送 ──

    /// 发弹幕弹窗开关：打开时暂停视频并记录原状态，关闭时若原先在播则恢复。
    /// 用户要求"点发弹幕先暂停"、"发送后弹幕飘过"——暂停保证输入的弹幕时间点
    /// 准确，恢复保证发完接着看。
    ///
    /// `cx` 用于"恢复播放时内核还在 `Opening`"这条路径：与 `TogglePlay`/`maybe_open`
    /// 同一套判据（[`play_dispatch`]）——有续播目标时不能排 `pending_play`（会从 0
    /// 起跑、把续播 seek 推后），改记欠账交给就绪探测链。
    fn set_danmaku_input_open(&mut self, open: bool, cx: &ComponentContext<Self>) {
        self.danmaku_input_open = open;
        // `RefMut` 活着时不能调 `&mut self` 方法，欠账先落在局部量
        let mut deferred: Option<f64> = None;
        if let Ok(mut guard) = self.player.try_borrow_mut()
            && let Some(p) = guard.as_mut()
        {
            if open {
                self.danmaku_was_playing.set(p.is_playing());
                if p.is_playing() {
                    p.pause();
                }
            } else {
                let was = self.danmaku_was_playing.get();
                if was && !p.is_playing() {
                    let saved = self.resume_pos.get();
                    if play_dispatch(p.state(), saved) == PlayDispatch::DeferUntilReady {
                        deferred = Some(saved);
                    } else {
                        p.play();
                    }
                }
            }
        }
        if let Some(saved) = deferred {
            if saved > 1.0 {
                self.resume_pos.set(0.0);
            }
            self.defer_play_until_ready(saved, cx);
        }
    }

    /// 发送弹幕：乐观回显（不等网络结果）+ 后台真实接口。
    ///
    /// 旧实现把回显挂在 mutation Success 分支——网络差时失败/超时则永不进入
    /// Success → 用户看不到自己的弹幕飘过。现在注入/清输入/收弹窗在请求发出时
    /// 即完成，请求结果只影响面板的"发送失败，重试"提示。
    fn send_danmaku(&mut self, cx: &ComponentContext<Self>) {
        let msg = self.danmaku_input.lock().unwrap().clone();
        if msg.trim().is_empty() {
            // 静默 return 会让"点了发送没反应"完全无从排查（用户 2026-09-29 反馈）。
            // 面板上的发送按钮本来就禁着（`send_ok` 要求非空），正常点不到这里；
            // 能走到这里说明是 Enter 快捷键绕过来了 —— 那正是"输入没进来"的症状。
            diag("[danmaku] SendDanmaku 到达但输入为空（Enter 快捷键绕过了按钮的 is_enabled）");
            return;
        }
        // 上限 100 字（与 `danmaku_input_panel` 的计数口径一致）。
        //
        // **这道守卫不能省**：面板的 Enter 快捷键绑在外层 `Grid` 的
        // `key_accelerators` 上，**绕过发送按钮的 `is_enabled`**——只禁按钮不禁
        // 快捷键的话，用户可以在输入超长时按 Enter 直接把请求发出去。
        if msg.trim().chars().count() > 100 {
            diag("[danmaku] 弹幕超过 100 字，已拦下未发送");
            return;
        }
        let Some((bvid, cid)) = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            // **current_cid 而不是 cid**：`cid` 恒为第一个分P 的 cid，分P 切换
            // 只更新 `current_cid` → 旧写法会把 P2 的弹幕发到 P1 上（文件内
            // 其它弹幕链路——拉取时间线/心跳上报——都用 current_cid）。
            .map(|d| (d.bvid.clone(), d.current_cid))
        else {
            return;
        };
        // 弹幕时间点 = 当前播放位置
        let progress_ms = (self.play_state.position.max(0.0) * 1000.0) as u32;
        // 乐观回显：注入自发言弹幕 + 清空输入 + 收起弹窗（触发暂停/恢复 →
        // 发完自动继续播放，弹幕飘过）。try_borrow_mut：借用冲突时跳过本地回显，
        // 服务器发送照常 fire。
        if let Ok(mut guard) = self.player.try_borrow_mut()
            && let Some(p) = guard.as_mut()
        {
            p.inject_self_danmaku(&msg, 0xFFFFFF, progress_ms as f64 / 1000.0);
        }
        // 清空输入 → 下一帧 `danmaku_input_panel` 把它作为 `.text("")` 声明出去，
        // 框自然变空。**不再需要"换 key 重建 TextBox"**：那是给"声明值恒空"的
        // 非受控写法打的补丁，而重建恰恰是"丢焦点 / 打断 IME 候选"的元凶
        // （`a169fac` 之前的注释记的就是这个）。受控之后清空只是一个赋值。
        *self.danmaku_input.lock().unwrap() = String::new();
        self.set_danmaku_input_open(false, cx);
        self.danmaku_send_state = ReqState::loading();
        cx.spawn_background(move |_| match send_danmaku(&bvid, cid, &msg, progress_ms) {
                Ok(()) => PlayerMsg::DanmakuSendDone(Ok(())),
                Err(e) => PlayerMsg::DanmakuSendDone(Err(e)),
        });
    }
}
// ===================== 组件方法：评论区 / 账号 / 控制条 / 采样 =====================

/// 每秒速率（`fps_tick` 差分算得）：诊断面板要显示"现在还剩多少"而不是
/// "从开播到现在一共多少"——累计计数在播放中根本不反映当前状况
/// （`渲染帧` 累计值只能看出"一直在涨"，看不出此刻是 30fps 还是 120fps）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct DiagRates {
    /// 解码帧率（每秒；= 内核解出的视频帧）
    decode_fps: f64,
    /// **真正上屏的视频帧率**（每秒；= `PresenterStats::presented_video_frames`
    /// 的微分）：本秒换了多少个**不同的**视频帧，可与 `decode_fps` 并列比较。
    ///
    /// ⚠️ 它不是 [`Self::render_fps`]：`rendered_video_frames` 数的是"提交渲染
    /// 的次数"，播放中包含没换帧的重复 present（30fps 素材在 120Hz 屏上 ≈120/s），
    /// 把它当视频帧率会得到远高于解码帧率的假数字（Erika `PresenterStats` 的
    /// 字段文档对此有明确警告）。
    presented_fps: f64,
    /// 合成提交帧率（每秒；= `PresenterStats::rendered_video_frames` 的微分，
    /// `render_tick` 真的做了取样/合成/present 的次数）。**它跟随显示器合成
    /// 帧率**，不代表视频的换帧速度。
    render_fps: f64,
    /// 本秒背压丢帧数
    drop_delta: u64,
    /// 本秒因空闲（未播放）跳过的 `render_tick` 数
    skip_delta: u64,
}

/// 内核诊断快照（每秒一次，经 `PlayerMsg::SetDiagStats` 落状态）：内核计数 +
/// 每秒速率。**只在诊断浮层开着时才送**——它的唯一消费者是 `diagnostic_panel`
/// （网络快照另有 `SetDiagNet`，控制条缓存条要用，无条件送）。
/// **每帧 `render_tick` 的耗时分解**（诊断浮窗「渲染细分」栏的来源）。
///
/// 为什么要有它（真机现象）：`[perf][CLIENT][1s]` 里 `tick(avg=11.32ms)` 只说明
/// "UI 每帧在 Erika 的 `render_tick` 里花了 11ms"，**不说明花在哪**。同一个
/// `presenter.rs::render_tick` 里依次跑：字幕泵 → **视频泵**（取解码帧 + 上传
/// 渲染器）→ 音频泵 → 时钟同步 → **弹幕计划** → **`render_current_frame`**，
/// 内核把这五段的 `Instant` 差值都记下来了（`PresenterRuntimeSnapshot`），
/// 这里只是**原样搬到面板上**——不重算、不近似。
///
/// 配套的帧计数把"视频帧走了哪条导入路径"摊开：`零拷贝`/`硬解`都是 GPU
/// 纹理直通，`CPU回退`涨说明每帧在做 CPU→GPU 拷贝（每帧十几毫秒的典型来源）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct TickBreakdown {
    /// 整个 `render_tick`（≈ 日志里的 `tick_avg`）。
    tick: Duration,
    /// `pump_video`：从解码器取帧 + `renderer.upload_player_frame`。
    pump_video: Duration,
    /// 弹幕计划/字形刷新（`refresh_stale_danmaku_plan` + 运动采样）。
    danmaku: Duration,
    /// `renderer.render_current_frame` 的 **CPU 侧**耗时（提交到 GPU 为止）。
    render: Duration,
    /// 渲染器自记的 **GPU 时间**。与 `render` 对照即可分清"CPU 提交慢"还是
    /// "GPU 真慢"（两者量级差不多的场景才需要继续细看）。
    gpu: Duration,
    /// 累计上屏过的**零拷贝**视频帧（GPU 纹理直通，无 CPU 拷贝）。
    zero_copy_frames: u64,
    /// 累计硬件解码帧数。
    hardware_frames: u64,
    /// 累计 CPU 回退导入帧数：**它涨 = 每帧在做 CPU→GPU 拷贝**。
    cpu_fallback_frames: u64,
    /// **视频帧交接栅栏**（Erika `wait_for_gpu`）的等待时长。
    ///
    /// 这是本面板**最重要的一格**，也是"拖动/缩放窗口不跟手、120Hz 拉不满"的
    /// 直接来源：该栅栏跑在宿主的 UI 渲染回调线程上（与 `WM_MOVING`/`WM_SIZING`
    /// 同一个线程），每个上屏视频帧调用一次。
    ///
    /// 历史缺陷：Erika 在该栅栏里用 `std::thread::sleep(1ms)` 轮询 GPU 完成，
    /// 而 Windows 默认系统时钟粒度是 **15.625ms**（进程未调 `timeBeginPeriod`），
    /// 于是"睡 1ms"实际睡满一个完整时钟中断周期 → **每个视频帧白等 ≈15.5ms**。
    /// 已改为阻塞式 `GetData`（由 GPU 中断唤醒）。
    ///
    /// **判读**：正常应 <1ms。若看到它回到 10ms+ 量级，说明栅栏重新成为瓶颈。
    wait_gpu: Duration,
    /// `Present1` 提交耗时。修复后应为**亚毫秒** —— 它用的是
    /// `DXGI_PRESENT_DO_NOT_WAIT`，本就是非阻塞设计。
    present: Duration,
    /// 字幕/HUD 平面准备耗时。
    overlay_prepare: Duration,
    /// 弹幕字形图集查找/光栅化 + 顶点构建耗时（CJK 新字形未命中图集时会变慢）。
    danmaku_prepare: Duration,
    /// 视频绘制提交耗时。
    draw_video: Duration,
    /// 叠加层（字幕 + 弹幕）绘制提交耗时。
    draw_overlay: Duration,
    /// `Present1` 真正提交进 DXGI 队列的累计次数。
    present_submitted: u64,
    /// `Present1` 因 `DXGI_ERROR_WAS_STILL_DRAWING` 被丢弃的累计次数。
    ///
    /// **它增长是好事**：说明队列满时 present 选择了**丢弃**而不是等待，
    /// UI 线程因此还能服务窗口消息。若它不涨而 `present` 耗时却很高，
    /// 那才是"present 在同步等 vsync"。
    present_dropped: u64,
    /// 栅栏累计调用次数（≈ 上屏视频帧数）。
    wait_gpu_calls: u64,
    /// 其中等待 >2ms 的次数。稳态播放应**恒为 0**；持续增长即回归信号。
    slow_wait_gpu: u64,
    // ===== present 的真实分布（为什么不能只看单点）=====
    //
    // `present` 字段是**最后一次**调用的耗时，一秒只留一个采样。真机 498 秒
    // 摊开后是 p50=0.41ms、p90=1.11ms、p99=14.55ms —— 单点既可能报 0.32ms
    // （看着很好）也可能报 1.88ms（看着很糟），**都不代表这一秒的真实水平**。
    // 下面这组分位数才能回答"present 到底稳不稳"。
    /// `Present1` 累计调用次数（均值 = [`Self::present_total`] ÷ 本值）。
    present_calls: u64,
    /// `Present1` 累计耗时。
    present_total: Duration,
    /// 单次 `Present1` 最长耗时。
    present_max: Duration,
    /// `Present1` 耗时超过 1ms 的次数。
    present_over_1ms: u64,
    /// `Present1` 耗时超过 8ms（120Hz 下一帧预算）的次数 —— **"在等合成器
    /// 一帧"的指纹**。它持续增长时，优化我们自己的计算没有意义。
    present_over_8ms: u64,
    /// `GetFrameStatistics` 是否可用。**false 时下面三个读数保持上次值**，
    /// 不能当 0 判读。
    frame_stats_available: bool,
    /// 显示器 vblank 速率，**毫赫兹**（120000 = 120.000Hz）。
    ///
    /// 这是"面板现在跑在几 Hz"的直接读数。掉帧时它掉到 60000 附近 = 面板/系统
    /// 真的切到了 60Hz；若仍接近 120000 而每 vblank 提交≈500‰，则是合成器在
    /// 我们这条链上按 60Hz 消费。
    display_refresh_hz_milli: u32,
    /// 每个 vblank 提交了几帧，千分之一（1000 = 1.000 帧/vblank）。
    presents_per_refresh_milli: u32,
    /// 每个 vblank 真正上屏了几帧，千分之一。
    shown_frames_per_refresh_milli: u32,
    /// 叠加层平面**真正执行** `UpdateSubresource` 的累计次数。
    overlay_plane_uploads: u64,
    /// 上传的叠加层平面总字节数。
    overlay_plane_upload_bytes: u64,
    /// 因内容与上次**逐字节相同**而跳过上传的累计次数。
    ///
    /// 静态字幕期间它应当持续增长而 `overlay_plane_uploads` 基本不动；字幕换句
    /// 时上传次数跳一次。这是"跳过"真的生效了的直接证据。
    overlay_plane_upload_skips: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct DiagSnapshot {
    stats: PresenterStats,
    rates: DiagRates,
    /// 每帧 `render_tick` 的耗时分解（见 [`TickBreakdown`]）。
    tick_breakdown: TickBreakdown,
    /// 音频输出**下溢（欠载）帧数**（累计；来自
    /// `PresenterRuntimeSnapshot::audio_output_underflow_frames`，与每秒日志行的
    /// "音频下溢累计"是同一个数）。
    ///
    /// **与 `stats.audio_failures` 不是一回事**：那个数的是输出操作
    /// （`pause` / `configure` / `push` / `start` / `stop`）返回 `Err` 的次数，
    /// 与"供不上数据"无关。曾把 `audio_failures` 当"音频欠载"显示——名字与真实
    /// 语义不符，所以拆成两行、各用各的来源。
    audio_underflow_frames: u64,
    /// 内核最近一次弹幕准备的结果（含被屏蔽条数按原因分类的计数）。
    ///
    /// `DanmakuPreparedStats` 是 `Copy` 的值类型，所以能塞进这个 `Copy` 快照；
    /// 诊断浮窗在渲染期读它、调 `filter_summary()` 拼那一行文字。
    danmaku_prepared: DanmakuPreparedStats,
    /// 编译失败的屏蔽规则条数（0 = 全部规则都生效）。
    danmaku_rule_errors: usize,
}

impl PlayerWindow {
    // ── 主评论列表（游标式拉取；首页替换、后续追加） ──

    fn fetch_comments(&mut self, cx: &ComponentContext<Self>) {
        let Some((aid, bvid_owner)) = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| (d.aid, d.bvid.clone()))
        else {
            return;
        };
        let hot = self.comment_sort == 0;
        let offset = self.comment_cursor.lock().unwrap().clone();
        // `is_first_page` 仍被后面区分"整表替换 / 追加"用到。
        let is_first_page = offset.is_none();
        // ⚠️ 不再有"条数上限"闸门（2026-10-24）：评论区已虚拟化，内存不随条数
        // 线性增长，用户要能从第一条看到最后一条。是否还有下一页只由接口给的
        // 游标（`offset`）决定——`is_end` 由 `on_comment_page` 按游标判。
        self.comment_state = ReqState::loading();
        let detail = self.detail.clone();
        let comments = self.comments.clone();
        let total = self.comment_total.clone();
        let cursor = self.comment_cursor.clone();
        let is_end = self.comment_is_end.clone();
        let error = self.comment_error.clone();
        // 代际快照（bvid + 排序 + 本次请求序号三者的等价物）：每次发请求取一个
        // 新代际，响应回来先比代际、不一致整条丢弃。旧实现只比 bvid——切排序时
        // 旧排序那一页仍然满足"bvid 相同"，会被当成**合法追加**塞进刚被替换的
        // 新排序列表：同一批 rpid 出现两次 → keyed 列表 key 重复。
        //
        // ⚠️ key 重复在 reactor 里是**致命**的，不是"这一条不显示"：
        //   · **声明期**（同一次声明里出现重复 key）→ reactor 拒绝整棵声明，
        //     并 shutdown 该窗口的 pump；
        //   · **运行期**（diff 之后才发现的重复）→ 走 `app/mod.rs` 的兜底
        //     `exit_ui_thread()` —— **UI 线程直接退出**（主窗口就是整个应用退出）。
        // 所以下面必须做数据侧去重，不能指望"渲染时自然消失"。
        // 局部名避开 `gen`（Rust 2024 的保留关键字，标识符位置直接报错）。
        let epoch = self.comments_gen.clone();
        let page_epoch = epoch.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        cx.spawn_background(move |_| {
            let result = api::comment::list(aid, hot, offset);
            // 网络往返期间用户可能已切排序 / 换视频 / 重试（那都会 +1 代际）
            if epoch.load(Ordering::Relaxed) != page_epoch {
                diag("[comment] 丢弃陈旧分页响应（代际已变）");
                return PlayerMsg::Noop;
            }
            match result {
                Ok(page) => {
                    // 陈旧响应丢弃：只比 bvid 字段（详情已被清空时同样丢弃）
                    let cur = detail.lock().unwrap().as_ref().map(|c| c.bvid.clone());
                    if cur.as_ref() != Some(&bvid_owner) {
                        return PlayerMsg::CommentPageDone(Err("陈旧响应".to_string()));
                    }
                    // 首页替换（切排序/换视频）；后续页追加（无限滚动）。
                    // **整体替换 `Arc`**：写侧在后台线程构造新表，渲染侧由此只
                    // clone Arc——省掉播放中每 500ms 一次的全量深拷贝。
                    let mut slot = comments.lock().unwrap();
                    // 按 rpid 去重（保留首次出现）：分页并发/重试会把同一批评论
                    // 追加两遍，keyed 列表 key 重复。key 重复是**致命**的（声明期
                    // 拒绝整棵声明 + shutdown 窗口 pump；运行期 `exit_ui_thread()`
                    // 直接退出 UI 线程），首页也走同一套（服务端偶发页内重复同样致命）。
                    let mut seen: HashSet<i64> = if is_first_page {
                        HashSet::with_capacity(page.items.len())
                    } else {
                        slot.iter().map(|c| c.rpid).collect()
                    };
                    let mut merged: Vec<CommentItem> = if is_first_page {
                        Vec::with_capacity(page.items.len())
                    } else {
                        slot.iter().cloned().collect()
                    };
                    for item in page.items {
                        if seen.insert(item.rpid) {
                            merged.push(item);
                        }
                    }
                    *slot = Arc::new(merged);
                    drop(slot);
                    *total.lock().unwrap() = page.total;
                    *cursor.lock().unwrap() = page.next_offset;
                    is_end.store(page.is_end, Ordering::Relaxed);
                    // 成功必须清 error：否则上次失败会把这次正常评论误显示成
                    // "评论加载失败"。
                    *error.lock().unwrap() = None;
                    PlayerMsg::CommentPageDone(Ok(()))
                }
                Err(e) => {
                    diag(format!("[comment] list aid={aid} hot={hot} 失败: {e}"));
                    *error.lock().unwrap() = Some(e.clone());
                    PlayerMsg::CommentPageDone(Err(e))
                }
            }
        });
    }

    fn on_comment_page(&mut self, result: Res<()>) {
        self.comment_state = req_state(result);
        // **解除滚动边沿标记**（2026-10-05，配合删掉手动「加载更多评论」按钮）。
        //
        // 触底观察只在"进入近底"的**上升沿**发消息（否则每个滚动像素都排一条）。
        // 而"评论不足一屏"时 `near_bottom` **恒为 true**（`viewport_height` 比
        // `extent_height` 还大）—— 于是：首拉 → 上升沿触发 → 加载一页 → 列表变长
        // → 布局变化让观察回调再来一次 → 但 `near_bottom` 仍是 true，与标记相同
        // → **被去重挡掉，永远不再翻页**。
        //
        // 删掉手动按钮后这条路就是唯一的翻页入口，所以必须在这里解除标记：
        // 下一帧观察（列表变长必然触发 `ViewChanged`）若仍处于近底就再发一页，
        // 于是自动填满一屏。若这批刚好填满/到底，`near_bottom` 变 false 或
        // `comment_is_end` 挡住，都自然停下 —— 不需要在这里判断"是否满一屏"。
        self.comment_scroll_armed.set(false);
    }

    /// 切排序：重置游标 + 触发重拉（热度/时间）。
    fn comment_sort_request(&mut self, sort: u32, cx: &ComponentContext<Self>) {
        if sort == self.comment_sort {
            return;
        }
        diag_log(&format!(
            "[comment] 排序切为 {}（重置游标）",
            if sort == 1 { "时间" } else { "热度" }
        ));
        *self.comment_cursor.lock().unwrap() = None;
        self.comment_is_end.store(false, Ordering::Relaxed);
        self.comment_sort = sort;
        self.comment_fetch_seq = self.comment_fetch_seq.wrapping_add(1);
        self.fetch_comments(cx);
    }

    // ── 楼中楼下钻视图：回复分页懒加载 ──

    fn open_thread(&mut self, rpid: i64, cx: &ComponentContext<Self>) {
        // 载荷只传 rpid（渲染期零拷贝，见「共 N 条回复」处的注释）：从当前
        // 评论列表取回那条楼根。取不到（理论上不会——按钮就渲染在列表项上，
        // 而列表只会在切视频时被整体换掉，此时楼中楼状态也一并重置）就静默
        // 返回，不开一个空的楼中楼页。
        let Some(root) = self.comment_by_id(rpid) else {
            diag(format!("[thread] 楼根已不在列表中，忽略打开 rpid={rpid}"));
            return;
        };
        *self.thread_replies.lock().unwrap() = Arc::new(Vec::new());
        self.thread_loaded_pages.store(0, Ordering::Relaxed);
        // **先按楼根自带的 `reply_count` 落总数**：主列表那条「共 N 条回复」用的就是
        // 它（现在是 `rcount`，见 `api::comment::to_item`）。先落它，页眉第一帧
        // 就和用户刚点的那个数字一致；接口的 `page.count` 随后只是**校验**，
        // 不再是"从 0 跳到 N"的一次视觉跳变。
        *self.thread_total.lock().unwrap() = root.reply_count.max(0) as u64;
        self.thread_is_end.store(false, Ordering::Relaxed);
        self.thread_fetch_seq = self.thread_fetch_seq.wrapping_add(1);
        self.thread_root = Some(root);
        // 换楼必须清掉"正在加载"：否则 `fetch_replies` 的重入守卫会把这次
        // 新楼的首次拉取挡掉（楼永远是空的）。上一栋楼在飞的响应由代际
        // 失效丢弃，不会串台、也不会写回本楼的加载态。
        self.thread_state = ReqState::Idle;
        self.fetch_replies(cx);
    }

    fn fetch_replies(&mut self, cx: &ComponentContext<Self>) {
        let Some(root) = self.thread_root.clone() else {
            return; // 未打开任何楼
        };
        if self.thread_is_end.load(Ordering::Relaxed) {
            return; // 已到底
        }
        // 重入守卫：同页并发拉两次会把同一批回复追加两遍（keyed key 重复）。
        // 页码（thread_loaded_pages）只在响应成功时才前进，所以"正在加载"期间
        // 任何再次进入（ReplySeq / ReplyAutoLoad）都必须直接返回。
        if self.thread_state.is_loading() {
            return;
        }
        // ⚠️ 不再有"回复条数上限"（2026-10-24）：楼中楼同样走 repeater 虚拟化，
        // 内存不随条数线性增长；是否到底只由接口游标决定。
        let Some(aid) = self.detail.lock().unwrap().as_ref().map(|d| d.aid) else {
            return;
        };
        let page = self.thread_loaded_pages.load(Ordering::Relaxed) + 1;
        let root_rpid = root.rpid;
        self.thread_state = ReqState::loading();
        let list = self.thread_replies.clone();
        let total = self.thread_total.clone();
        let pages = self.thread_loaded_pages.clone();
        let end = self.thread_is_end.clone();
        // 代际：换楼（open_thread 又会发一次请求）后，上一栋楼的在飞响应必须
        // 整条丢弃——旧实现只清列表、不校验，旧楼的回复会被追加进新楼的列表。
        // 局部名避开 `gen`（Rust 2024 保留关键字）。
        let epoch = self.thread_gen.clone();
        let page_epoch = epoch.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        cx.spawn_background(move |_| {
            let result = api::comment::replies_page(aid, root_rpid, page);
            if epoch.load(Ordering::Relaxed) != page_epoch {
                diag("[comment] 丢弃陈旧的楼中楼响应（代际已变）");
                return PlayerMsg::Noop;
            }
            match result {
                Ok(p) => {
                    let mut guard = list.lock().unwrap();
                    // 整体替换 Arc（同主评论列表）：后台线程构造新表，渲染侧只
                    // clone Arc。追加同样按 rpid 去重（保留首次出现）。
                    let mut seen: HashSet<i64> = guard.iter().map(|c| c.rpid).collect();
                    let mut merged: Vec<CommentItem> = guard.iter().cloned().collect();
                    for item in p.items.iter() {
                        if seen.insert(item.rpid) {
                            merged.push(item.clone());
                        }
                    }
                    let fetched = merged.len() as u64;
                    *guard = Arc::new(merged);
                    if p.total > 0 {
                        // 取 `max`：楼根自带的 `rcount` 与接口的 `page.count` 实测
                        // 一致（探针 12/12），但如果哪一方偏小，**页眉宁可显示大的**
                        // ——显示小了用户会以为"就这么多、加载完了"而过早停止滚动。
                        let prev = *total.lock().unwrap();
                        *total.lock().unwrap() = prev.max(p.total);
                    }
                    pages.store(page, Ordering::Relaxed);
                    // 判底：空页 / 累计拉满该楼总数 / 本页不满一页
                    let done = p.items.is_empty()
                        || (p.total > 0 && fetched >= p.total)
                        || p.items.len() < 20;
                    end.store(done, Ordering::Relaxed);
                    drop(guard);
                    PlayerMsg::ReplyPageDone(Ok(()))
                }
                Err(e) => {
                    diag(format!(
                        "[comment] replies_page aid={aid} root={root_rpid} page={page} 失败: {e}"
                    ));
                    PlayerMsg::ReplyPageDone(Err(e))
                }
            }
        });
    }

    fn on_reply_page(&mut self, result: Res<()>) {
        self.thread_state = req_state(result);
        // 同 `on_comment_page`：解除滚动边沿标记，否则"回复不足一屏"时
        // `near_bottom` 恒 true、去重会挡掉后续所有翻页，而删掉手动
        // 「加载更多回复」按钮后这条路就是唯一入口了。
        self.thread_scroll_armed.set(false);
    }

    // ── 发评论 / 回复 ──

    fn send_comment(&mut self, cx: &ComponentContext<Self>) {
        // 输入框内容：先校验再克隆。输入框保留原文（发送失败可重试），
        // 故 pending 需要独立一份。
        if self.comment_input.lock().unwrap().trim().is_empty() {
            return;
        }
        if !comment_len_ok(&self.comment_input.lock().unwrap()) {
            return;
        }
        let msg = self.comment_input.lock().unwrap().clone();
        *self.pending_comment.lock().unwrap() = Some((msg, 0, 0, String::new()));
        self.reply_target = None; // 收起楼中楼回复框
        self.comment_send_req = self.comment_send_req.wrapping_add(1);
        self.dispatch_comment_send(cx);
    }

    fn send_reply(&mut self, cx: &ComponentContext<Self>) {
        let msg = self.reply_input.lock().unwrap().clone();
        if msg.trim().is_empty() {
            return;
        }
        if !comment_len_ok(&msg) {
            return;
        }
        let Some((root, parent, name)) = self.reply_target.clone() else {
            return;
        };
        *self.pending_comment.lock().unwrap() = Some((msg, root, parent, name));
        self.reply_target = None;
        self.comment_send_req = self.comment_send_req.wrapping_add(1);
        self.dispatch_comment_send(cx);
    }

    /// 评论/回复真实接口 + 发送后风控双遍延迟检测。
    fn dispatch_comment_send(&mut self, cx: &ComponentContext<Self>) {
        // **先确认 detail 就绪，再 take pending**。
        //
        // 旧实现顺序反了：`pending_comment.take()` 之后才查 detail，detail
        // 未就绪就直接 return —— 用户刚敲的评论内容**被静默丢弃**，而按钮状态
        // 还停在 Idle（`comment_send_state` 没进 loading），用户看到的是
        // "点了发送没反应"，内容也找不回来。现在未就绪时**不消费** pending，
        // 并给出可见的失败反馈。
        // **只取需要的两个字段**：`VideoDetailModel` 含 `related`（20~40 项、
        // 每项多个 String）/`pages`/`desc` 等大字段，整模型 clone 在这个"每次
        // 发评论都会走"的路径上是上百次无谓堆分配。这里只用 aid 与 title。
        let Some((aid, video_title)) = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| (d.aid, d.title.clone()))
        else {
            self.comment_send_state =
                ReqState::Error("视频信息尚未加载完成，请稍后再发送".to_string());
            diag("[comment] detail 未就绪，发送已取消（内容保留，可重试）");
            return;
        };
        let Some((msg, root, parent, _name)) = self.pending_comment.lock().unwrap().take() else {
            return;
        };
        self.comment_send_state = ReqState::loading();
        let sent_arc = self.sent_rpid.clone();
        // 清掉上一轮的 rpid：风控复检任务靠这个槽判断"本次发送是否成功"，
        // 残留的旧 rpid 会让它在本次发送失败时去检**上一条评论**。
        *self.sent_rpid.lock().unwrap() = None;
        // ── 风控复检任务 ──
        //
        // **与发送任务同作用域**（`cx.spawn_background`）：窗口关闭 → 作用域退休
        // → token 置位 → 分段 sleep 立即返回，不再继续发 `check_comment` 请求。
        // 旧实现用裸 `std::thread::spawn` + 一次 10 分钟 `sleep`：关窗后线程
        // 仍存活 ≥10 分钟，还会继续打 B 站接口（实测风控场景下等于继续踩风控）。
        let ck_sent = self.sent_rpid.clone();
        let ck_title = video_title.clone();
        cx.spawn_background(move |token| {
            // 等发送任务把 rpid 写进共享槽（最多 30s）。
            let mut waited = Duration::ZERO;
            let sent = loop {
                if let Some(sent) = ck_sent.lock().unwrap().clone() {
                    break Some(sent);
                }
                if token.is_cancelled() || waited >= Duration::from_secs(30) {
                    break None;
                }
                sleep(Duration::from_millis(250));
                waited += Duration::from_millis(250);
            };
            let Some((rpid, msg, root)) = sent else {
                return PlayerMsg::Noop; // 发送失败/超时，无需检测
            };
            let run_check = |round: &str, notify_always: bool| {
                let result = check_comment(aid, rpid, &msg, root);
                let (ok, body) = match result {
                    Ok(text) => (true, text),
                    Err(text) => (false, text),
                };
                diag(format!(
                    "[comment-check] {round} aid={aid} rpid={rpid} ok={ok} {body}"
                ));
                // 通知策略：首检必通知；复检只在异常时通知（正常静默）。
                // 结论落诊断日志：reactor 未导出系统通知 API（全仓库
                // grep 无 `send_app_notification` 之类条目），此处只写
                // `crate::core::diag`，不弹系统通知。
                if notify_always || !ok {
                    let shown = match ck_title.chars().count() {
                        n if n > 24 => {
                            format!("{}…", ck_title.chars().take(24).collect::<String>())
                        }
                        _ => ck_title.clone(),
                    };
                    diag(format!(
                        "[comment-notify] 评论检查（{round}）· {shown} → {body}"
                    ));
                }
            };
            // **发送后风控双遍延迟检测**（PiliPlus biliSendCommAntifraud 同款）：
            // 15s 首检（初步放行）+ 10min 复检（AI 审核长延迟）。
            if sleep_or_cancelled(Duration::from_secs(15), &token) {
                return PlayerMsg::Noop;
            }
            run_check("15秒", true);
            if sleep_or_cancelled(Duration::from_secs(600), &token) {
                return PlayerMsg::Noop;
            }
            run_check("10分钟", false);
            PlayerMsg::Noop
        });
        // ── 发送任务 ──
        cx.spawn_background(move |_| match add(aid, &msg, root, parent) {
            Ok(rpid) => {
                // 风控检测用：把 add 的 rpid 存入共享槽
                *sent_arc.lock().unwrap() = Some((rpid, msg.clone(), root));
                PlayerMsg::CommentSendDone(Ok(()))
            }
            Err(e) => PlayerMsg::CommentSendDone(Err(e)),
        });
    }

    /// 发送成功 → 重置游标刷新第一页（新评论/回复上屏）。
    /// 评论的**赞按钮**（可点 toggle）——**一级 / 二级评论共用**。
    ///
    /// 行为：点一下亮、再点一下灭。乐观更新在 [`Self::toggle_comment_like`] 里做
    /// （先翻面再发请求），失败回滚，连点有 `comment_like_inflight` 去重防乱序。
    ///
    /// **为什么二级评论也要用同一个**：之前二级评论给的是"纯 `SymbolIcon` + 纯
    /// 文字"，看上去像按钮却点不动 —— 用户反馈"只能看不能点，这是个 bug"。
    /// 一处构造、两处复用，比在两个函数里各写一遍再祈祷它们同步可靠。
    ///
    /// ⚠️ 这里**刻意只用 `corner_radius`、不用 `resource_overrides`**。
    /// 曾经写成 `.resource_overrides(PlayerWindow::control_corner())`，结果是
    /// **评论数 > 0 时点评论 tab 必崩**（评论数 = 0 走"暂无评论"分支、从不建这个
    /// 按钮，所以正常）：进程光速消失、无 hang、无任何日志，Windows 事件日志记
    /// `Microsoft.ui.xaml.dll` / `0xC000027B` / 固定偏移 `0x3a9dbd`。
    ///
    /// 定位过程（逐档二分实测，每档都"只渲染 1 条"先排除数量阈值）：
    ///   整条评论退化成纯文本            → 不崩（问题在 comment_item 内）
    ///   + 卡片 Border                  → 不崩
    ///   + 头像/LV·UP 徽章/正文          → 不崩
    ///   + 页脚整行                     → **崩**
    ///   页脚 HyperlinkButton → Button   → **仍崩**（排除 HyperlinkButton）
    ///   赞按钮 → 纯文本                 → 不崩（锁定赞按钮）
    ///   赞按钮只去掉 resource_overrides → **不崩**（确诊）
    ///
    /// 机制：`resource_overrides` 走 `FrameworkElement.Resources` 的 `IMap.Insert`
    /// （`native/winui/mod.rs::set_resource_overrides`），会触发 XAML 重新求值该子树
    /// 里所有 `{ThemeResource}`——正是 reactor 文档里记录的同一条崩溃路径
    /// （`SerializeEffectDescription → MsgBlobCreateShared → CoreUICallSend`，
    /// `0x80040111`，见 `app/mod.rs::App::theme_resources`）。动作栏那排按钮同样
    /// 只用 `resource_overrides` 却没事，差别在**时机**：它们开窗就挂好了，而这个
    /// 按钮是**切 tab 时才插进一棵已在渲染、且 Erika 交换链正在 present 的树**。
    ///
    /// `control_corner()` 文档本身给的就是两条路径：元素级 `corner_radius` 管控件
    /// 自身、`resource_overrides` 管模板里按资源键取值的子元素。这个按钮内容只有
    /// 图标 + 文字，第 1 条足够，第 2 条换不来任何观感却要赔上崩进程。
    /// **评论区里任何控件都不要加 `resource_overrides`。**
    /// 单条评论的点赞按钮。
    ///
    /// 做成**关联函数**（不是 `&self` 方法）：评论列表走 `ItemsRepeater` 后，
    /// 渲染闭包要求 `Fn(usize) -> View + 'static`，捕获 `&self` 会撞
    /// "borrowed data escapes outside of method"。改读 [`CommentRowState`] 快照
    /// 后就没有借用问题，可以安全地在闭包里调用。
    fn comment_like_button(
        state: &CommentRowState,
        sender: &LocalSender<PlayerMsg>,
        c: &CommentItem,
    ) -> View {
        let rpid = c.rpid;
        // 本地覆盖优先（用户刚点过），否则服务端值。`action == 1` 才是已赞
        // （2=已点踩），见 `api::comment::to_item`。
        let (liked, like_count) = state
            .comment_like_overrides
            .get(&rpid)
            .copied()
            .unwrap_or((c.liked, c.like.max(0)));
        Button::new()
            .style(if liked {
                ButtonStyle::Accent
            } else {
                ButtonStyle::Subtle
            })
            .is_enabled(!state.comment_like_inflight.contains(&rpid))
                    .corner_radius(CornerRadius::uniform(Self::CONTROL_RADIUS_PX))
                    // `resource_overrides` 的 `ControlCornerRadius` 承担）。
            .on_click(sender.message(PlayerMsg::LikeComment(rpid)))
            .content(
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(3.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        // ⚠️ `SymbolIcon` 没有 `foreground()` 可设（见 `action_btn_content` 的注释），
                        // 所以这里的图标只能继承主题前景；下方计数显式上了色。
                        SymbolIcon::new().symbol(Symbol::Like),
                        caption(fmt_count(like_count as u64)).foreground(if liked {
                                kit::accent()
                            } else {
                                kit::text_secondary()
                        }),
                    )),
            )
            .into()
    }

    /// 打开某评论者的 UP 空间（点头像）。
    ///
    /// 复用全站统一入口 [`crate::window::up::open_up_window`]（走 `window_bus` 的
    /// `WindowRequest::Up`，与首页「我的」、视频作者入口、搜索结果同一个实现），
    /// 不在播放窗里另开一套。
    ///
    /// **匿名评论者（`mid <= 0`）不响应**：接口没给 mid 时点头像会开出一个 mid=0
    /// 的空 UP 空间，比不响应更糟。渲染侧也已按 `mid` 决定要不要挂这个回调。
    fn open_commenter_up(&self, mid: i64) {
        if mid <= 0 {
            diag("[comment] 匿名评论者，跳过 UP 空间（无 mid）");
            return;
        }
        diag(format!("[comment] 打开评论者 UP 空间 mid={mid}"));
        open_up_window(mid as u64);
    }

    /// 评论点赞 toggle：**乐观更新 + 后台请求**。
    ///
    /// 「乐观」= 先按当前显示状态翻面并改计数，请求失败再回滚。理由：点赞是
    /// 高频轻操作，等网络往返会让按钮看起来"没反应"，用户连点好几次。
    ///
    /// 防连点乱序：`comment_like_inflight` 里已有这条就**直接返回**——B 站的
    /// 点赞接口是"设置"语义（`action` 二值 0/1）而不是"自增"，乱序到达会让最终
    /// 状态与用户最后一次意图相反。
    fn toggle_comment_like(&mut self, rpid: i64, cx: &ComponentContext<Self>) {
        if !self.comment_like_inflight.insert(rpid) {
            // 已有请求在飞：按钮此刻是禁点的（`is_enabled`），这条只是兜底
            // ——防的是"禁点生效前的那一瞬间"和键盘/程序化调用。
            return;
        }
        // 当前显示态 = 本地覆盖优先，否则服务端值。
        let (cur_liked, cur_count) = self
            .comment_like_overrides
            .get(&rpid)
            .copied()
            .unwrap_or_else(|| {
                self.comment_by_id(rpid)
                    .map_or((false, 0), |c| (c.liked, c.like))
            });
        let next_liked = !cur_liked;
        let next_count = (cur_count + if next_liked { 1 } else { -1 }).max(0);
        self.comment_like_overrides
            .insert(rpid, (next_liked, next_count));

        let Some(aid) = self.detail.lock().unwrap().as_ref().map(|d| d.aid) else {
            self.comment_like_inflight.remove(&rpid);
            return;
        };
        let rpid_send = rpid;
        // 回滚用的旧值：请求失败时写回。
        let prev = (cur_liked, cur_count);
        cx.spawn_background(move |_| {
            let result = api::comment::set_like(aid, rpid_send, next_liked);
            PlayerMsg::CommentLikeDone((rpid_send, result))
        });
        self.comment_like_rollback.insert(rpid, prev);
    }

    /// 点赞请求回来：成功就确认覆盖值，失败把按钮翻回点之前的样子。
    fn on_comment_like_done(&mut self, rpid: i64, result: Result<(), String>) {
        self.comment_like_inflight.remove(&rpid);
        if let Err(e) = result {
            if let Some(prev) = self.comment_like_rollback.remove(&rpid) {
                self.comment_like_overrides.insert(rpid, prev);
            }
            diag(format!("[comment] 点赞失败 rpid={rpid}: {e}"));
        } else {
            self.comment_like_rollback.remove(&rpid);
        }
    }

    /// 按 rpid 找一条评论（点赞回滚时需要它的服务端原值）。
    fn comment_by_id(&self, rpid: i64) -> Option<CommentItem> {
        self.comments.lock().ok()?.iter().find(|c| c.rpid == rpid).cloned()
    }

    fn on_comment_send_done(&mut self, result: Res<()>, cx: &ComponentContext<Self>) {
        self.comment_send_state = req_state(result);
        if !self.comment_send_state.is_success() {
            return;
        }
        *self.comment_cursor.lock().unwrap() = None;
        self.comment_is_end.store(false, Ordering::Relaxed);
        self.comment_fetch_seq = self.comment_fetch_seq.wrapping_add(1);
        self.fetch_comments(cx);
        // 楼中楼详情开着 → 同步刷新回复列表
        if self.thread_root.is_some() {
            *self.thread_replies.lock().unwrap() = Arc::new(Vec::new());
            self.thread_loaded_pages.store(0, Ordering::Relaxed);
            *self.thread_total.lock().unwrap() = 0;
            self.thread_is_end.store(false, Ordering::Relaxed);
            self.thread_fetch_seq = self.thread_fetch_seq.wrapping_add(1);
            // 同 open_thread：清加载态，免得重入守卫把这次刷新挡掉
            self.thread_state = ReqState::Idle;
            self.fetch_replies(cx);
        }
    }

    // ── 账号动作 ──

    fn request_toview(&mut self, cx: &ComponentContext<Self>) {
        self.toview_req = self.toview_req.wrapping_add(1);
        let bvid = self.bvid.clone();
        self.toview_state = ReqState::loading();
        cx.spawn_background(move |_| match add_toview(&bvid) {
            Ok(()) => PlayerMsg::ToviewDone(Ok(())),
            Err(e) => PlayerMsg::ToviewDone(Err(e)),
        });
    }

    fn request_action(&mut self, action: PlayAction, cx: &ComponentContext<Self>) {
        let n = self.action_req.map(|(_, n)| n + 1).unwrap_or(0);
        self.action_req = Some((action, n));
        let Some(bvid) = self.detail.lock().unwrap().as_ref().map(|d| d.bvid.clone()) else {
            return;
        };
        let like_val = self.has_like;
        self.action_state = ReqState::loading();
        cx.spawn_background(move |_| {
            let result = match action {
                // 点赞 toggle：已赞 → 取消赞，未赞 → 点赞
                PlayAction::Like => like_video(&bvid, !like_val),
                PlayAction::Coin => coin_video(&bvid),
            };
            match result {
                Ok(()) => PlayerMsg::ActionDone(bvid, Ok(action)),
                Err(e) => {
                    diag(format!("[action] {action:?} 失败: {e}"));
                    PlayerMsg::ActionDone(bvid, Err(e))
                }
            }
        });
    }

    fn on_action_done(&mut self, bvid: &str, result: Res<PlayAction>) {
        // **陈旧响应丢弃**：切视频后旧响应不能把"上一个视频点过赞"写到新视频上
        //（`has_like` / `d.like` 都会错位）。同 detail/danmaku 的陈旧防护口径。
        if self.bvid != bvid {
            diag(format!(
                "[action] 丢弃陈旧响应 bvid={bvid}（当前 {}）",
                self.bvid
            ));
            return;
        }
        match result {
            Ok(act) => {
                // 点赞/投币成功 → 本地更新状态与计数（服务器已生效）
                match act {
                    PlayAction::Like => {
                        let new_like = !self.has_like;
                        self.has_like = new_like;
                        self.update_detail(|d| {
                            d.like =
                                (d.like as i64 + if new_like { 1 } else { -1 }).max(0) as u64;
                        });
                    }
                    PlayAction::Coin => {
                        self.has_coin = true;
                        self.update_detail(|d| {
                            d.coin = d.coin.saturating_add(1);
                        });
                    }
                }
                self.action_state = ReqState::Success(act);
            }
            Err(e) => self.action_state = ReqState::Error(e),
        }
    }

    fn on_relation_done(&mut self, bvid: &str, result: Res<(bool, bool, bool)>) {
        // 陈旧响应丢弃（同 `on_action_done`）
        if self.bvid != bvid {
            diag(format!(
                "[relation] 丢弃陈旧响应 bvid={bvid}（当前 {}）",
                self.bvid
            ));
            return;
        }
        match result {
            Ok((like, coin, favorite)) => {
                self.has_like = like;
                self.has_coin = coin;
                self.has_fav = favorite;
                self.rel_state = req_ok();
            }
            Err(e) => self.rel_state = ReqState::Error(e),
        }
    }

    /// 分享（本地操作，无需登录）：复制链接 / 精确分享 / 浏览器打开。
    ///
    /// **真正的执行放在 `cx.spawn_background`**：`copy_to_clipboard` 走
    /// `Command::output()` **同步等待** PowerShell 进程，冷启动实测 1~2 秒
    /// （旧注释写的"约 200ms，可接受"是错的）——在 UI 线程上执行就是点一下
    /// 「复制链接」整窗卡死无响应（消息泵被堵住，控制条/关闭按钮全不响应）。
    /// UI 线程只做"取详情快照 + 拼文本"（都是很轻的活），进程调用全部进后台。
    fn run_share_action(&self, act: ShareAction, cx: &ComponentContext<Self>) {
        let snapshot = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| (d.bvid.clone(), d.title.clone(), d.up_name.clone()));
        let Some((bvid, title, up_name)) = snapshot else {
            // 详情未就绪：给可见反馈（旧实现也返回这句，这里改为直接落状态）
            let _ = cx.sender().send(PlayerMsg::SetShareFeedback(Some(
                "视频信息未就绪".to_string(),
            )));
            return;
        };
        let link = format!("https://www.bilibili.com/video/{bvid}");
        let pos = self.play_state.position;
        let text = match act {
            ShareAction::CopyLink | ShareAction::OpenBrowser => link,
            // 精确分享：带当前播放时间（PiliPlus 同款 ?t= 秒）
            ShareAction::CopyPrecise => format!("{}?t={}", link, pos.max(0.0) as u64),
            ShareAction::CopyText => format!("{title} UP主: {up_name} - {link}"),
        };
        cx.spawn_background(move |_| {
            let fb: Res<()> = match act {
                ShareAction::OpenBrowser => open_browser(&text),
                _ => copy_to_clipboard(&text),
            };
            let msg = match fb {
                Ok(()) => match act {
                    ShareAction::OpenBrowser => "已在默认浏览器打开".to_string(),
                    _ => "已复制到剪贴板".to_string(),
                },
                Err(e) => format!("操作失败: {e}"),
            };
            PlayerMsg::SetShareFeedback(Some(msg))
        });
    }

    fn request_follow(&mut self, cx: &ComponentContext<Self>) {
        self.follow_action_req = self.follow_action_req.wrapping_add(1);
        let Some(fid) = self.detail.lock().unwrap().as_ref().map(|d| d.up_mid) else {
            return;
        };
        if fid == 0 {
            return;
        }
        let target = !self.followed;
        self.follow_state = ReqState::loading();
        cx.spawn_background(move |_| match follow_up(fid, target) {
            Ok(()) => PlayerMsg::FollowDone(fid, Ok(())),
            Err(e) => PlayerMsg::FollowDone(fid, Err(e)),
        });
    }

    fn on_follow_query_done(&mut self, fid: u64, result: Res<RelationState>) {
        // 陈旧响应丢弃：切视频后旧 UP 主的关注状态不能写到新 UP 主上
        if self.detail.lock().unwrap().as_ref().map(|d| d.up_mid) != Some(fid) {
            diag(format!("[follow] 丢弃陈旧关注查询响应 fid={fid}"));
            return;
        }
        match result {
            Ok(st) => {
                self.followed = st.followed;
                self.follow_blocked = st.blocked;
                self.follow_query_state = req_ok();
            }
            Err(e) => self.follow_query_state = ReqState::Error(e),
        }
    }

    fn on_follow_done(
        &mut self,
        fid: u64,
        result: Res<()>,
        cx: &ComponentContext<Self>,
    ) {
        // 陈旧响应丢弃（同上）：否则会把新视频的"关注"按钮状态直接反转错。
        if self.detail.lock().unwrap().as_ref().map(|d| d.up_mid) != Some(fid) {
            diag(format!("[follow] 丢弃陈旧关注响应 fid={fid}"));
            return;
        }
        match result {
            Ok(()) => self.follow_state = req_ok(),
            // 失败也回源：服务端可能是"已在目标状态"之外的真实拒绝（如拉黑中），
            // 本地 `followed` 仍应以上一次查询为准——不能因为一次失败就翻转。
            Err(e) => self.follow_state = ReqState::Error(e),
        }
        // 成功后**回源**而不是本地反转：本地 `self.followed` 可能本来就与服务端
        // 不一致（这正是本 bug 的成因——查询时的 attribute 解析错误），拿它取反
        // 会把错误状态固化下来。服务端是唯一真源，多一次查询换状态绝对正确。
        self.query_follow(fid, cx);
    }

    /// 查询 UP 关注关系并回写到 `self.followed`（提取自 `kick_account_queries`）。
    ///
    /// 两个调用点共用：详情就绪时的首次查询，以及关注操作成功后的回源校正。
    fn query_follow(&mut self, fid: u64, cx: &ComponentContext<Self>) {
        self.follow_query_state = ReqState::loading();
        cx.spawn_background(move |_| match up_relation(fid) {
            Ok(st) => PlayerMsg::FollowQueryDone(fid, Ok(st)),
            Err(e) => {
                diag(format!("[follow] 关注状态查询失败: {e}"));
                PlayerMsg::FollowQueryDone(fid, Err(e))
            }
        });
    }

    /// 拉收藏夹列表。
    ///
    /// 调用时机变了：收藏面板改用原生 `Flyout` 之后**没有"打开"这个事件**
    /// （`Flyout` 无 `IsOpen` 读数/事件），所以列表改成在**详情就绪时**预拉一次
    /// （而不是等用户点收藏）。收藏夹是登录用户的小集合，一次预拉换来"点开即
    /// 有内容"，比点开时转圈更好。
    ///
    /// 顺带在这里**串上"反查本视频在哪些夹里"**：它依赖收藏夹列表，且只在已收藏
    /// 时才有意义（未收藏就没有可移除的位置）。
    fn load_fav_folders(&mut self, cx: &ComponentContext<Self>) {
        self.fav_state = ReqState::loading();
        // 浮窗内容缓存失效（加载态变了）。
        self.fav_state_rev.fetch_add(1, Ordering::Relaxed);
        let folders = self.fav_folders.clone();
        let folders_rev = self.fav_folders_rev.clone();
        cx.spawn_background(move |_| {
            // nav() 需要登录 cookie；未登录直接提示，不阻塞 UI 线程
            let Ok(Some(user)) = nav() else {
                return PlayerMsg::FavLoaded(Err("未登录".to_string()));
            };
            match fav_folders(user.mid) {
                Ok(list) => {
                    *folders.lock().unwrap() = list;
                    // 浮窗内容缓存失效（收藏夹表变了）。在**后台线程**推进，
                    // 所以用原子而不是 `Cell`（见 `fav_folders_rev` 字段注释）。
                    folders_rev.fetch_add(1, Ordering::Relaxed);
                    PlayerMsg::FavLoaded(Ok(Vec::new()))
                }
                Err(e) => {
                    diag(format!("[fav] 收藏夹加载失败: {e}"));
                    PlayerMsg::FavLoaded(Err(e))
                }
            }
        });
    }

    fn on_fav_loaded(&mut self, result: Res<Vec<FavFolderModel>>, cx: &ComponentContext<Self>) {
        let ok = result.is_ok();
        self.fav_state = req_state(result);
        // 浮窗内容缓存失效（加载态/错误态变了：`req_state` 把 Loading 换成
        // Success/Error，浮窗里的"加载中…/加载失败"分支要跟着切）。
        self.fav_state_rev.fetch_add(1, Ordering::Relaxed);
        // 收藏夹到手后才反查"本视频在哪些夹里"（依赖列表里的 media_id）。
        // 只在**已收藏**时查：未收藏就没有可移除的位置，查了也是空。
        if ok && self.has_fav {
            let aid = self.detail.lock().unwrap().as_ref().map(|d| d.aid);
            if let Some(aid) = aid {
                self.probe_fav_folders(aid, cx);
            }
        }
    }

    /// 反查"本视频在哪些收藏夹里"（后台，串行 N 次请求）。
    ///
    /// 这是"已收藏时点按钮直接取消收藏"的前提 —— 取消接口要传 media_id，而
    /// relation 查询只给布尔值。查不到时按钮会**退回打开收藏夹面板**
    /// （见 `fav_can_remove_directly`），不会"点了没反应"。
    fn probe_fav_folders(&mut self, aid: u64, cx: &ComponentContext<Self>) {
        let folder_ids: Vec<u64> = self
            .fav_folders
            .lock()
            .unwrap()
            .iter()
            .map(|f| f.id)
            .collect();
        if folder_ids.is_empty() {
            self.fav_probe_state = req_ok();
            return;
        }
        self.fav_probe_state = ReqState::loading();
        let slots = self.fav_in_folders.clone();
        let expected = self.expected_bvid.clone();
        let bvid = self.bvid.clone();
        cx.spawn_background(move |_| {
            let probe = folders_containing_aid(aid, &folder_ids);
            // 陈旧响应丢弃：切视频后不能把上一个视频的收藏位置写到新视频上
            if *expected.lock().unwrap() != bvid {
                return PlayerMsg::FavProbeDone(aid, Err("陈旧响应".to_string()));
            }
            *slots.lock().unwrap() = probe.hits.iter().copied().collect();
            PlayerMsg::FavProbeDone(aid, Ok(probe))
        });
    }

    fn on_fav_probe_done(&mut self, aid: u64, result: Res<FavProbe>) {
        match result {
            Ok(probe) if !probe.is_reliable() => {
                // **全部收藏夹都查失败**：不能把"没查到"当成"没收藏"。
                //
                // `fav_in_folders` 保持空 → `fav_can_remove_directly` 返回 false →
                // 点取消收藏会**退回收藏夹面板**而不是静默失败，这就是安全的那一侧。
                // 但必须打点**并把状态标成 Error**：否则"全失败"与"真没收藏"在界面上
                // 完全一样（都表现为"没有收藏位置"），事后无从区分 —— 而前者是
                // 风控/断网造成的假象，据此改用户的收藏状态就是错的。
                diag(format!(
                    "[fav] aid={aid} 反查收藏夹全部失败（{} 个夹），位置未知：取消收藏将退回面板，不会误报未收藏",
                    probe.failed
                ));
                self.fav_probe_state = ReqState::Error("收藏位置查询失败".to_string());
            }
            Ok(_) => {
                self.fav_probe_state = ReqState::Success(());
                if self.fav_in_folders.lock().unwrap().is_empty() {
                    // 已收藏却一个夹都没找到：relation 与收藏夹列表不一致（收藏夹被删过 /
                    // 视频在"默认收藏夹"这类特殊位置）。打点便于日后定位，不静默。
                    diag(format!(
                        "[fav] 已收藏但未在任何收藏夹中找到 aid={aid}：取消收藏将退回面板"
                    ));
                }
            }
            Err(e) => {
                self.fav_probe_state = ReqState::Error(e.clone());
                diag(format!("[fav] 反查收藏夹失败 aid={aid}: {e}"));
            }
        }
    }

    /// 是否可以"直接取消收藏"（不必先弹收藏夹面板）。
    ///
    /// 判据是**确实拿到了位置**，不是"已收藏"：
    /// - 已收藏 + 反查出位置 → 直接取消（用户要的交互）；
    /// - 已收藏 + 位置未知（还在查 / 查失败 / 查出来是空）→ **退回面板**，
    ///   让用户自己挑要移除哪个，绝不"点了没反应"。
    /// - 未收藏 → 走面板选夹（本函数不被调用）。
    fn fav_can_remove_directly(&self) -> bool {
        self.has_fav && !self.fav_in_folders.lock().unwrap().is_empty()
    }

    /// 取消收藏：从**所有**命中的收藏夹里移除。
    ///
    /// 移除全部而不是只移除一个：用户点收藏按钮的语义是"取消我对这个视频的收藏"，
    /// 而这个视频可能同时在多个收藏夹里（官方客户端也这么处理）。逐个尝试、
    /// 单个失败不影响其它 —— 全失败才报错。
    fn remove_fav(&mut self, cx: &ComponentContext<Self>) {
        let Some(aid) = self.detail.lock().unwrap().as_ref().map(|d| d.aid) else {
            return;
        };
        let targets: Vec<u64> = self.fav_in_folders.lock().unwrap().iter().copied().collect();
        if targets.is_empty() {
            diag("[fav] 取消收藏：没有已知收藏夹位置，跳过");
            return;
        }
        self.fav_remove_state = ReqState::loading();
        let expected = self.expected_bvid.clone();
        let bvid = self.bvid.clone();
        cx.spawn_background(move |_| {
            let mut last_err = String::new();
            for media_id in targets {
                if let Err(e) = unfavorite_video(aid, media_id) {
                    last_err = e;
                }
            }
            if *expected.lock().unwrap() != bvid {
                return PlayerMsg::FavRemoveDone(aid, Err("陈旧响应".to_string()));
            }
            if last_err.is_empty() {
                PlayerMsg::FavRemoveDone(aid, Ok(()))
            } else {
                PlayerMsg::FavRemoveDone(aid, Err(last_err))
            }
        });
    }

    fn on_fav_remove_done(&mut self, aid: u64, result: Res<()>) {
        self.fav_remove_state = req_state(result);
        if !self.fav_remove_state.is_success() {
            return;
        }
        // 陈旧响应丢弃（同 `on_fav_add_done`）：否则把星标点空、计数 -1 会写到
        // **新视频**头上。
        if self.detail.lock().unwrap().as_ref().map(|d| d.aid) != Some(aid) {
            diag(format!("[fav] 丢弃陈旧取消收藏响应 aid={aid}"));
            return;
        }
        self.has_fav = false;
        self.fav_in_folders.lock().unwrap().clear();
        self.update_detail(|d| {
            d.favorite = d.favorite.saturating_sub(1);
        });
    }

    fn add_fav(&mut self, media_id: u64, cx: &ComponentContext<Self>) {
        let Some(aid) = self.detail.lock().unwrap().as_ref().map(|d| d.aid) else {
            return;
        };
        self.fav_add_req = Some((aid, media_id));
        self.fav_add_state = ReqState::loading();
        cx.spawn_background(move |_| match favorite_video(aid, media_id) {
                Ok(()) => PlayerMsg::FavAddDone(aid, Ok(())),
                Err(e) => PlayerMsg::FavAddDone(aid, Err(e)),
        });
    }

    fn on_fav_add_done(&mut self, aid: u64, result: Res<()>) {
        self.fav_add_state = req_state(result);
        if !self.fav_add_state.is_success() {
            return;
        }
        // **陈旧响应丢弃**：网络往返期间用户可能已经切到别的视频，此时把星标
        // 点实、把计数 +1 会写到**新视频**头上（`has_fav` / `d.favorite` 一起错）。
        if self.detail.lock().unwrap().as_ref().map(|d| d.aid) != Some(aid) {
            diag(format!("[fav] 丢弃陈旧收藏响应 aid={aid}"));
            return;
        }
        // 收藏成功后星标实心、计数+1
        self.has_fav = true;
        // 记下"刚收藏进了哪个夹"：这样**紧接着再点一次**能直接取消，不必等反查
        // （反查要串行 N 次请求，收藏完立刻点是最常见的路径）。
        if let Some((_, media_id)) = self.fav_add_req {
            self.fav_in_folders.lock().unwrap().insert(media_id);
            self.fav_probe_state = req_ok();
        }
        self.update_detail(|d| {
            d.favorite = d.favorite.saturating_add(1);
        });
    }

    // ── 控制条 / 采样 ──

    /// 1s 静止检查：距最后一次交互 <3s（鼠标在动）或正在拖进度条 → 保持显示，
    /// 下个周期再查；否则（静止无交互）→ 隐藏。对应 PiliPlus
    /// showControlDuration=3s 行为——鼠标停下控制条就消失，再动又出现。
    /// 控制条自动隐藏判定。**返回本拍是否真的隐藏了**（调用方据此决定要不要
    /// 续拍，见 `PlayerMsg::ControlsTick` 分支）。
    fn controls_tick(&mut self) -> bool {
        // 两个时钟各管一段，**不能混用**：
        // - 交互锚点（`controls_last_active_at`）走单调钟——间隔测量必须免疫
        //   墙钟回拨（回拨会让差值饱和成 0 → 判定"刚交互过"→ 永不自动隐藏）；
        // - `last_value_at` 由 Slider 回调以**墙钟**写入（见 on_value_changed），
        //   比它必须同用墙钟。
        let now = policy_now_ms();
        let last = self.controls_last_active_at.get();
        // 拖进度条中不自动隐藏（PiliPlus isSeeking 保护）。`last_value_at` 仅
        // 用户真实拖拽刷新（轮询程序刷新的 ValueChanged 被时间戳过滤掉）
        let dragging = now_ms().saturating_sub(self.last_value_at.get()) < 1200;
        if now.saturating_sub(last) < 3000 || dragging {
            return false; // 期间有交互或在拖 → 交给调用方重排下一次
        }
        diag_log(&format!(
            "[controls] auto-hide idle={}ms",
            now.saturating_sub(last)
        ));
        self.set_controls_visible(false);
        true
    }

    /// 统一写控制条可见性（**必须成对写镜像 `controls_visible_cell`**）。
    ///
    /// 镜像的唯一读者是指针移动回调（见 `controls_visible_cell` 注释）：它靠
    /// 镜像决定"要不要排队一条消息把控制条唤出来"。漏写就会要么叫不醒
    /// （镜像停在 true 而实际已隐藏）、要么每帧白唤（镜像停在 false）。
    fn set_controls_visible(&mut self, visible: bool) {
        self.controls_visible = visible;
        self.controls_visible_cell.set(visible);
    }

    /// 每秒刷新 FPS 面板 + 流诊断数据（原 1s DispatcherTimer 闭包）。
    /// 返回（网络快照, 内核快照）：网络那条**无条件**要落状态（控制条缓存条
    /// 靠它），内核那条只在诊断浮层开着时才落（见调用点）。
    fn fps_tick(&mut self) -> (NetworkDiag, DiagSnapshot) {
        // 差分基线全部是**实例字段**（原为 7 个进程级 static）：两个窗口的
        // `fps_tick` 在同一 UI 线程交替执行，进程级 static 会让 `swap` 互相偷走
        // 基线 → 后跑的窗口算出 "视频 0 fps" / 网络速度 "0.00 MB/s"。
        let frames = self.ui_frames.get();
        let ui_fps = frames.saturating_sub(self.fps_last_frames.replace(frames));
        let tick_ms = self.tick_us.get() as f64 / 1000.0;
        // 每帧 tick 耗时聚合取走（无条件取，空闲期计数清零，避免暂停后恢复时
        // avg/max 混入长时间窗的陈旧采样）
        let (tick_n, tick_avg, tick_max) = take_ticks();
        // **真正上屏的视频帧率**：`presented_video_frames` 微分（本秒换了多少个
        // 不同的视频帧）。**不要退回 `rendered_video_frames`**：那是"提交渲染的
        // 次数"，播放中包含没换帧的重复 present → 30fps 素材在 120Hz 屏上会显示
        // ~120fps 的假数字（Erika `PresenterStats::presented_video_frames` 的字段
        // 文档明确警告过）。合成提交速率另算进 `rates.render_fps`，两者并列显示。
        let mut video_fps = 0.0f64;
        let mut rates = DiagRates {
            skip_delta: 0,
            ..Default::default()
        };
        let mut stats = PresenterStats::default();
        let mut net = NetworkDiag::default();
        // 内核快照（每秒一次、结构体拷贝 <1KB）：**无条件取**，不挂在下面
        // "有活动播放"的条件块里——诊断浮窗需要的是"这一刻的真值"，缺采样会让
        // 「音频欠载」「屏蔽命中」「规则错误」显示成陈旧值或 0（0 会被读成
        // "没有下溢/没有屏蔽"，与"没采样"是两回事）。
        let mut audio_underflow_frames = 0u64;
        // 内核弹幕准备结果（取自上面那次 `runtime_snapshot()`，与音频欠载同源），
        // 随 `DiagSnapshot` 一起交出去——诊断浮窗的「弹幕」栏要用。
        let mut danmaku_prepared = DanmakuPreparedStats::default();
        let mut danmaku_rule_errors = 0usize;
        // 每帧 render_tick 的耗时分解（同一次 `runtime_snapshot()` 取走）。
        let mut tick_bd = TickBreakdown::default();
        // try_borrow 同渲染回调：与其他回调的 borrow_mut 撞车时跳过本轮
        //（下轮 timer 再采样），不能 panic abort。
        if let Ok(g) = self.player.try_borrow()
            && let Some(p) = g.as_ref()
        {
            stats = p.stats();
            // 两条基线都**无条件推进**：本秒没进"有活动"分支时也要保持基线新鲜，
            // 否则下次进入时会跨越多秒、差分出远高于真实值的速率。
            video_fps = stats.presented_video_frames.saturating_sub(
                self.fps_last_presented
                    .replace(stats.presented_video_frames),
            ) as f64;
            let render_fps = stats
                .rendered_video_frames
                .saturating_sub(self.fps_last_rendered.replace(stats.rendered_video_frames))
                as f64;
            let snap = p.runtime_snapshot();
            audio_underflow_frames = snap.audio_output_underflow_frames;
            // 弹幕屏蔽的可见反馈：被屏蔽条数按原因分类 + 规则编译失败条数。
            // 取的是**内核实际准备结果**，所以它反映的是"这一条规则在真数据上
            // 真的拦掉了多少"，而不是配置里写了什么。
            danmaku_prepared = snap.current_danmaku_prepared;
            danmaku_rule_errors = snap.current_danmaku_rule_error_count;
            // 渲染细分：内核记的同一次 tick 的分解，原样搬上面板（不重算）。
            tick_bd = TickBreakdown {
                tick: snap.last_tick_duration,
                pump_video: snap.last_video_pump_duration,
                danmaku: snap.last_danmaku_plan_duration,
                render: snap.last_render_current_duration,
                gpu: snap.renderer.last_gpu_duration,
                zero_copy_frames: snap.renderer.zero_copy_video_frames,
                hardware_frames: snap.renderer.hardware_video_frames,
                cpu_fallback_frames: snap.renderer.cpu_video_frame_fallbacks,
                // —— 根因指标（本次新增）——
                wait_gpu: snap.renderer.last_wait_gpu_duration,
                present: snap.renderer.last_present_duration,
                overlay_prepare: snap.renderer.last_overlay_prepare_duration,
                danmaku_prepare: snap.renderer.last_danmaku_prepare_duration,
                draw_video: snap.renderer.last_draw_video_duration,
                draw_overlay: snap.renderer.last_draw_overlay_duration,
                present_submitted: snap.renderer.present_submitted,
                present_dropped: snap.renderer.present_dropped,
                wait_gpu_calls: snap.renderer.wait_gpu_calls,
                slow_wait_gpu: snap.renderer.slow_wait_gpu_count,
                // —— present 分布 / 合成器节拍 / 叠加上传（本次新增）——
                present_calls: snap.renderer.present_calls,
                present_total: snap.renderer.present_total,
                present_max: snap.renderer.present_max,
                present_over_1ms: snap.renderer.present_over_1ms,
                present_over_8ms: snap.renderer.present_over_8ms,
                frame_stats_available: snap.renderer.frame_stats_available,
                display_refresh_hz_milli: snap.renderer.display_refresh_hz_milli,
                presents_per_refresh_milli: snap.renderer.presents_per_refresh_milli,
                shown_frames_per_refresh_milli: snap.renderer.shown_frames_per_refresh_milli,
                overlay_plane_uploads: snap.renderer.overlay_plane_uploads,
                overlay_plane_upload_bytes: snap.renderer.overlay_plane_upload_bytes,
                overlay_plane_upload_skips: snap.renderer.overlay_plane_upload_skips,
            };
            // 空闲跳过的渲染 tick：暂停/未播放时"该跳的帧真的跳了"的直接证据
            //（暂停前 n≈110/s，暂停后 n≈1/s 保活 + skip≈110/s）。
            rates.skip_delta = p
                .skipped_ticks()
                .saturating_sub(self.fps_last_skipped.replace(p.skipped_ticks()));
            // 流诊断浮窗数据：网络/缓冲快照。**速度用字节差分自算**——Erika
            // est_bps 是源内 2s EMA，慢网下长时间贴底不动，观感"速度不可信"。
            // 面板同时显示两者（差分=突发、est=2s 均值），见 `diagnostic_panel`。
            //
            // 差分的**实际粒度 = 宿主 1s 的 FPS 采样周期**（本函数由
            // `PlayerMsg::Fps` 的 1s 自唤醒链驱动）。下面 `dt_s >= 0.3` 只是
            // **下限守卫**（挡同秒内重复采样、避免 `dt_s` 为 0 时除零），并没有
            // "0.3s 差分"这回事：1s 周期下它恒真、`dt_s` 恒 ≈1.0。
            let mut nd = p.network_diag();
            let now_ms_dl = now_ms();
            let at = self.fps_last_dl_at.replace(now_ms_dl);
            let dt_s = now_ms_dl.saturating_sub(at) as f64 / 1000.0;
            if dt_s >= 0.3 {
                let v_dl = nd.video.downloaded_bytes;
                let a_dl = nd.audio.downloaded_bytes;
                let pv = self.fps_last_dl_v.replace(v_dl);
                let pa = self.fps_last_dl_a.replace(a_dl);
                nd.video.download_speed_bps = v_dl.saturating_sub(pv) as f64 / dt_s;
                nd.audio.download_speed_bps = a_dl.saturating_sub(pa) as f64 / dt_s;
                // HTTP 请求速率（次/秒）：**同一次采样、同一个 `dt_s`** 的差分，
                // 与上面的字节差分完全同口径（不再另立窗口——如"下载速度 ÷
                // 每请求均值"那样混两个窗口）。
                // `http_requests` 是 Erika 的**进程级单调**计数（含重试与断点
                // 续传、换源不清零），故这里只需 saturating_sub 兜底任何计数
                // 回退（进程重启后首帧）就绝不会算出负速率。
                let v_req = nd.video.http_requests;
                let a_req = nd.audio.http_requests;
                let pvr = self.fps_last_req_v.replace(v_req);
                let par = self.fps_last_req_a.replace(a_req);
                nd.video.http_req_per_s = v_req.saturating_sub(pvr) as f64 / dt_s;
                nd.audio.http_req_per_s = a_req.saturating_sub(par) as f64 / dt_s;
            }
            // —— 播放性能 1s 汇总（[perf][CLIENT][1s] 行，实时落盘 diag 日志）——
            // 有活动播放（渲染过帧或任一流未销毁）才输出，窗口空闲不打噪音。
            if stats.rendered_video_frames > 0 || nd.video.active || nd.audio.active {
                let drop_delta = stats
                    .video_frame_backpressure_drops
                    .saturating_sub(
                        self.fps_last_drops
                            .replace(stats.video_frame_backpressure_drops),
                    );
                rates.decode_fps = stats
                    .decoded_video_frames
                    .saturating_sub(self.fps_last_decoded.replace(stats.decoded_video_frames))
                    as f64;
                // 上屏 = 真的换了帧的次数（`video_fps`）；合成 = 提交渲染的次数
                // （`render_fps`）。两个都不许互相冒充，见 `DiagRates` 字段文档。
                rates.presented_fps = video_fps;
                rates.render_fps = render_fps;
                rates.drop_delta = drop_delta;
                // `snap` 在上面（本块之外）已经取过一次：这里不重复调用
                // `runtime_snapshot()`，它带出来的字段（音频下溢 / 弹幕准备 /
                // 规则错误）在上面就已落好。
                let mem = ProcessInfo::get();
                // 缓冲口径（与面板一致）：**前沿** = cache_end（在文件中的绝对
                // 位置，含整片预载桶 covered_until）；**窗** = 当前 demux 窗口
                // 宽度（cache_end - cache_start）。旧写法只打"窗宽 / 总长"这个
                // 比值并叫"缓冲 x%"，与面板/进度条的"前沿 %"不是一回事。
                let v_front = nd.video.cache_end as f64 / 1048576.0;
                let v_win = nd.video.cache_end.saturating_sub(nd.video.cache_start) as f64
                    / 1048576.0;
                let v_total = nd.video.content_length.unwrap_or(0) as f64 / 1048576.0;
                let a_front = nd.audio.cache_end as f64 / 1048576.0;
                let a_win = nd.audio.cache_end.saturating_sub(nd.audio.cache_start) as f64
                    / 1048576.0;
                let a_total = nd.audio.content_length.unwrap_or(0) as f64 / 1048576.0;
                let pos = p.position();
                let dur = p.duration().unwrap_or(0.0);
                let state = p.state();
                // HTTP 请求画像一并落盘（与浮窗那一行**同数据源**）：卡顿是
                // **事后**报告的，"刚刚又卡了"能拿到的唯一凭据就是这行 1s 日志
                // ——浮窗只有瞬时值，回看不到。有了它才能把"卡在哪一秒"与当时
                // 的请求速率/每请求均值对齐（判定 CDN 限速 vs 流水线空转）。
                let http_req_kb = if nd.video.http_requests > 0 {
                    nd.video.http_request_bytes as f64 / nd.video.http_requests as f64 / 1024.0
                } else {
                    0.0
                };
                // **网络段不许把"不需要下载"显示成"没有速度"**：整片已缓冲完时
                // `download_speed_bps` / `est_bps` 必然是 0，直接打
                // `0KB/s(est 0)` 读起来像断网——而同一行旁边正写着
                // `缓冲 v=前沿18.9/19MB`（真机事故现场）。
                let v_net_label = if nd.video.whole_file_cached {
                    "已完整缓冲".to_string()
                } else {
                    format!(
                        "{:.0}KB/s(est {:.0})",
                        nd.video.download_speed_bps / 1024.0,
                        nd.video.est_bps / 1024.0
                    )
                };
                let a_net_label = if nd.audio.whole_file_cached {
                    "已完整缓冲".to_string()
                } else {
                    format!(
                        "{:.0}KB/s(est {:.0})",
                        nd.audio.download_speed_bps / 1024.0,
                        nd.audio.est_bps / 1024.0
                    )
                };
                event(
                    Source::Client,
                    "1s",
                    format!(
                        "state={state:?} t={pos:.1}/{dur:.1}s | 渲染 ui={ui_fps}fps tick(n={tick_n} avg={tick_avg:.2} max={tick_max:.2}ms) 跳过={skip}/s | 内核 视频={video_fps:.1}fps 合成={render_fps:.0}fps 解码={decode:.1}fps 背压丢帧+{drop_delta} 导入失败={} 渲染失败={} 音频下溢累计={} 队列={:.2}s | 缓冲 v=前沿{v_front:.1}/{v_total:.0}MB 窗{v_win:.1}MB a=前沿{a_front:.1}/{a_total:.0}MB 窗{a_win:.1}MB 在飞v+a={}/{} | 网络 v={v_net_label} a={a_net_label} | HTTP v={}次(均{:.0}KB,≈{:.1}/s) | mem rss={:.0}MB commit={:.0}MB | 渲染细分 tick={:.2}ms 泵v={:.2} 弹幕={:.2} render={:.2} gpu={:.2} | 视频帧 零拷贝{} 硬解{} CPU回退{} | 弹幕atlas={:.2}ms 顶点={:.2}ms",
                        stats.import_failures,
                        stats.render_failures,
                        snap.audio_output_underflow_frames,
                        snap.audio_output_queued_duration.map_or(0.0, |d| d.as_secs_f64()),
                        nd.video.prefetch_in_flight,
                        nd.audio.prefetch_in_flight,
                        nd.video.http_requests,
                        http_req_kb,
                        nd.video.http_req_per_s,
                        mem.current_rss as f64 / 1048576.0,
                        mem.current_commit as f64 / 1048576.0,
                        // —— 渲染细分（**定位"tick 多少 ms 花在哪"的唯一入口**）——
                        //
                        // `tick(avg=11.32ms)` 只说明"UI 每帧在 Erika 的
                        // `render_tick` 里花了 11ms"，不说明花在哪。这五项是内核
                        // 自己记的**同一次 tick 的分解**（都是 `Instant::now()`
                        // 差值，等于 `tick_avg` 的构成项），一眼能分清：
                        //   · 泵v     = `pump_video`（解码帧取走 + 上传渲染器）；
                        //   · 弹幕    = 弹幕计划/字形（`refresh_stale_danmaku_plan`）；
                        //   · render  = `renderer.render_current_frame` 的 CPU 侧耗时；
                        //   · gpu     = 渲染器自己记的 GPU 时间（与 render 对照即知
                        //               "CPU 提交"还是"GPU 真慢"）；
                        // 后面的帧计数把"视频帧走了哪条导入路径"直接摊开：
                        // 零拷贝/硬解都是 GPU 纹理直通，`CPU回退` 涨说明每帧在做
                        // CPU→GPU 拷贝（那是最典型的每帧十几毫秒的来源）。
                        snap.last_tick_duration.as_secs_f64() * 1000.0,
                        snap.last_video_pump_duration.as_secs_f64() * 1000.0,
                        snap.last_danmaku_plan_duration.as_secs_f64() * 1000.0,
                        snap.last_render_current_duration.as_secs_f64() * 1000.0,
                        snap.renderer.last_gpu_duration.as_secs_f64() * 1000.0,
                        snap.renderer.zero_copy_video_frames,
                        snap.renderer.hardware_video_frames,
                        snap.renderer.cpu_video_frame_fallbacks,
                        snap.renderer.last_danmaku_atlas_duration.as_secs_f64() * 1000.0,
                        snap.renderer.last_danmaku_vertex_build_duration.as_secs_f64() * 1000.0,
                        skip = rates.skip_delta,
                        decode = rates.decode_fps,
                    ),
                );
                // —— 渲染分解（独立一行；**不改动上面的 1s 汇总行**）——
                //
                // 为什么必须单独一行、且必须给出 `UI占用`：
                // `tick(n=60 avg=15.22 max=16.37ms)` 只说明"UI 每帧花 15ms"，
                // 但**没有说这 15ms 占掉了 UI 线程多少**。宿主把渲染挂在
                // `CompositionTarget::Rendering` 上，那个线程同时服务
                // `WM_MOVING`/`WM_SIZING`/`WM_NCLBUTTONDOWN` —— 窗口拖拽与缩放
                // 的跟手程度只由这一个数字决定：
                //
                //     UI占用 = n × avg / 1000ms
                //
                // 45% 以下：窗口操作基本跟手；>80%：鼠标消息只能挤缝隙，拖拽、
                // 最大化/最小化、对角线缩放会明显发涩。
                //
                // **判读要点（按重要性排序）**：
                //   1. `栅栏` —— 视频帧交接的 GPU 等待。它是**根因指标**：跑在
                //      UI 线程上，每个上屏视频帧一次。历史缺陷下 ≈15.5ms/次
                //      （`sleep(1ms)` 轮询撞 15.625ms 系统时钟粒度），已改为
                //      阻塞 `GetData`。修复后应 <1ms，且 `慢栅栏` 应当恒为 0。
                //      注意 `栅栏` 包含在 `泵v` 里（交接发生在上传新帧时）。
                //   2. `present 提交/丢弃` —— 二者都涨说明 DO_NOT_WAIT 正常丢弃
                //      满队列帧（这是**好事**，UI 线程不被 vsync 卡住）；若
                //      `present` 耗时很高而丢弃不涨，才是同步等待。
                //   3. `弹幕准备` —— CJK 字形未命中图集时的光栅化成本，密集弹幕
                //      视频（如数万条）下会升高。
                let sum_tick_ms = tick_n as f64 * tick_avg;
                let ui_busy_pct = ui_busy_percent(tick_n, tick_avg);
                // present 的**均值**：累计耗时 ÷ 累计次数。`present_calls == 0`
                // 时给 0 且下面的分布段会显示"共 0 次"，不会被误读成"很快"。
                let present_mean_ms = if tick_bd.present_calls == 0 {
                    0.0
                } else {
                    tick_bd.present_total.as_secs_f64() * 1000.0 / tick_bd.present_calls as f64
                };
                event(
                    Source::Client,
                    "render",
                    format!(
                        "UI占用={ui_busy_pct:.1}% Σtick={sum_tick_ms:.0}ms/s (n={tick_n} avg={tick_avg:.2} max={tick_max:.2}ms) | 一拍={:.2}ms 泵v={:.2}[栅栏{:.2} 慢{}/{}] 弹幕计划={:.2} render={:.2}[准备{:.2} 绘制{:.2} present={:.2}] | present 提交{} 丢弃{} | 视频帧 零拷贝{} 硬解{} CPU回退{} | present 均{:.2} 最大{:.2}ms >1ms{} >8ms{} (共{}次) | 面板{:.1}Hz{} 每vblank提交{:.2}帧 上屏{:.2}帧 | 叠加上传{}次/{:.0}KB 跳过{}",
                        tick_bd.tick.as_secs_f64() * 1000.0,
                        tick_bd.pump_video.as_secs_f64() * 1000.0,
                        tick_bd.wait_gpu.as_secs_f64() * 1000.0,
                        tick_bd.slow_wait_gpu,
                        tick_bd.wait_gpu_calls,
                        tick_bd.danmaku.as_secs_f64() * 1000.0,
                        tick_bd.render.as_secs_f64() * 1000.0,
                        tick_bd.danmaku_prepare.as_secs_f64() * 1000.0,
                        tick_bd.draw_video.as_secs_f64() * 1000.0
                            + tick_bd.draw_overlay.as_secs_f64() * 1000.0,
                        tick_bd.present.as_secs_f64() * 1000.0,
                        tick_bd.present_submitted,
                        tick_bd.present_dropped,
                        tick_bd.zero_copy_frames,
                        tick_bd.hardware_frames,
                        tick_bd.cpu_fallback_frames,
                        present_mean_ms,
                        tick_bd.present_max.as_secs_f64() * 1000.0,
                        tick_bd.present_over_1ms,
                        tick_bd.present_over_8ms,
                        tick_bd.present_calls,
                        tick_bd.display_refresh_hz_milli as f64 / 1000.0,
                        if tick_bd.frame_stats_available {
                            ""
                        } else {
                            "(不可用)"
                        },
                        tick_bd.presents_per_refresh_milli as f64 / 1000.0,
                        tick_bd.shown_frames_per_refresh_milli as f64 / 1000.0,
                        tick_bd.overlay_plane_uploads,
                        tick_bd.overlay_plane_upload_bytes as f64 / 1024.0,
                        tick_bd.overlay_plane_upload_skips,
                    ),
                );
            }
            net = nd;
        }
        // ⚠️ `fps_text` 的**唯一读者**是诊断浮层里那行 `text_block(&self.fps_text)`
        // （整块包在 `if debug_overlay { .. } else { StackPanel::new() }` 里）。
        // 默认配置下 `debug_overlay = false`，所以下面这一次 `GetProcessMemoryInfo`
        // 系统调用 + 三次 `String` 分配**算完就扔**。
        //
        // 门控到 `debug_overlay`：打开浮层那一刻 `SetDiagOpen(true)` 会补发一条
        // `Fps`（见该分支），所以不会显示陈旧值。1 次/s 的频率下这点开销本可忽略，
        // 但它是一次**纯浪费的系统调用**，没有理由留着。
        if get().debug_overlay {
            // 进程内存（WS MB）挂进 FPS 行：测"越用越多"的增长曲线
            let mem_txt = proc_working_set_mb()
                .map(|m| format!(" · mem {m:.0}MB"))
                .unwrap_or_default();
            // 空闲跳过数直接进 FPS 行：暂停/未播放时一眼能看出"帧真的跳过了"
            //（tick 耗时聚合 n 归零，跳过数 ≈ 满频帧率）。
            let skip_txt = if rates.skip_delta > 0 {
                format!(" · 跳过 {}f", rates.skip_delta)
            } else {
                String::new()
            };
            self.fps_text = format!(
                "UI {ui_fps} fps · tick {tick_ms:.1}ms · 视频 {video_fps:.0} fps{mem_txt}{skip_txt}"
            );
        }
        // 诊断快照由调用点落状态（网络那条直接赋值，内核那条经 `SetDiagStats`
        // 消息且只在浮层开着时发——见 `PlayerMsg::Fps` 分支）。
        (
            net,
            DiagSnapshot {
            stats,
            rates,
            audio_underflow_frames,
            danmaku_prepared,
            danmaku_rule_errors,
            tick_breakdown: tick_bd,
            },
        )
    }
}
// ===================== 组件方法：open 主流程 =====================

impl PlayerWindow {
    /// 点播放 / 详情就绪 / 画质分P 切换完成 → open（probe 门禁已弱化为诊断）。
    ///
    /// 与原 `use_effect((detail_mutation, bvid, play_requested))` 的依赖一致，
    /// 只是触发点改为各状态变更处显式调用。
    fn maybe_open(&mut self, cx: &ComponentContext<Self>) {
        diag(format!(
            "[open-effect] 触发 probe={} play_req={} detail={}",
            if self.probe_state.is_success() {
                "Success"
            } else if self.probe_state.is_loading() {
                "Loading"
            } else if self.probe_state.error().is_some() {
                "Error"
            } else {
                "Idle"
            },
            self.play_requested,
            if self.detail_state.is_success() {
                "Success"
            } else {
                "not-ready"
            }
        ));
        if !self.detail_state.is_success() {
            return;
        }
        // 用户**新点击**播放（请求计数递增）→ 退出结束态：结束横幅/推荐网格
        // 消失，恢复常规播放界面。effect 也会因无关原因重跑（计数未变）——
        // 只在计数确实递增时清，防止结束横幅未点播就被弹掉。
        {
            let req_now = self.play_requested;
            if req_now > self.last_handled_play_req.load(Ordering::Relaxed) {
                self.last_handled_play_req
                    .store(req_now, Ordering::Relaxed);
                self.ended = false;
            }
        }
        // 进入窗口即 open（**不等 probe 完成**）：detail 就绪就拉流缓存。
        // probe 是后台 HEAD（无 cookie，B 站 CDN 常拒 404/405），只作 mirror
        // 参考。源不可播时由 poll 自愈按序换源兜底。
        diag("[open-effect] 放行 → open");
        // **只取本函数用得到的字段，不整模型深拷贝**：`VideoDetailModel` 含
        // `related`（20~40 项、每项多个 String）/`pages`/`collection`/`desc`，
        // 而本函数在"点播放 / 每次自愈重跑"的路径上都要走一遍——整模型 clone
        // 是上百次堆分配 + 几百 KB 垃圾（同 `PlayerUiData::detail` 注释里的账）。
        // 实际只用到：bvid、cid、qn、两对 DASH 地址、play_error。
        let Some((
            d_bvid,
            d_cid,
            d_qn,
            d_play_error,
            d_dash_video,
            d_dash_audio,
            d_alt_video,
            d_alt_audio,
        )) = self.detail.lock().unwrap().as_ref().map(|d| {
            (
                d.bvid.clone(),
                d.current_cid,
                d.current_qn,
                d.play_error.clone(),
                d.dash_video_url.clone(),
                d.dash_audio_url.clone(),
                d.alt_video_url.clone(),
                d.alt_audio_url.clone(),
            )
        })
        else {
            return;
        };
        // 纵深防御：detail 必须对应当前选中的视频（bvid 切换帧的状态可能仍是
        // 旧 Success），一旦错位还走到这里，开播 = "标题已是新视频、内容还是
        // 上一个"。不一致只等新详情。
        if d_bvid != self.bvid {
            diag(format!(
                "[open-effect] detail({})≠当前 bvid({})，跳过 open 等新详情",
                d_bvid, self.bvid
            ));
            return;
        }
        // 播放器处于 Error（流失败/自愈耗尽）：下方两条"捷径"（同 URL play /
        // 已打开 play）都不适用——play() 会被拒（Error→Playing 非法转换），必须
        // 完整重开（Error→Opening 合法）。重开前：
        // ① 当前进度种进 resume——重开后的续播从这里 seek；
        // ② 若自愈链曾耗尽 → 按 default 重拉 play_url（放弃镜像重写）。
        // **try_borrow 防闪退**（本文件统一约定）：借用冲突时按"不在 Error"处理，
        // 走下面的常规 open 路径，而不是 panic abort。
        let player_in_error = self
            .player
            .try_borrow()
            .ok()
            .and_then(|g| g.as_ref().map(|p| p.state() == PlayerState::Error))
            .unwrap_or(false);
        if self.play_requested > 0
            && player_in_error
            // 自愈进行中（已提交重开、等 Ready 补播）不另起炉灶：双 open 竞态会
            // 把播放器落在"pos=0 暂停"的黑屏死态。
            && !self.resume_after_heal.load(Ordering::Relaxed)
        {
            let cur = self
                .player
                .try_borrow()
                .ok()
                .and_then(|g| g.as_ref().map(|p| p.position()))
                .unwrap_or(0.0);
            if cur > 1.0 {
                self.resume_pos.set(cur);
            }
            if self.heal_exhausted.load(Ordering::Relaxed)
                // 节流 30 秒：这段在 500ms 轮询里跑，而风控失败换 CDN 完全无效，
                // 不节流就是每半秒打一次 play_url（越试越触发风控）。
                // 锚点走单调钟（policy_now_ms）：间隔测量必须免疫墙钟回拨
                // （回拨会让差值饱和成 0 → 节流恒过 → 每 tick 踩一次风控）。
                && policy_now_ms().saturating_sub(self.heal_reload_at.load(Ordering::Relaxed))
                    >= HEAL_RELOAD_INTERVAL_MS
            {
                self.heal_reload_at.store(policy_now_ms(), Ordering::Relaxed);
                let downgrade = current_name() != "default";
                if downgrade {
                    diag("[open] 自愈链耗尽 → 按 default 重拉 play_url（镜像临时降级）");
                } else {
                    diag("[open] 自愈链耗尽 → 重拉 play_url（换一批源）");
                }
                // **重拉必须进后台**：`play_stream_for_qn_with_cdn` 是同步网络
                // 往返，慢网数秒——旧实现在 `update`（UI 线程）里直接调，等于
                // 把消息泵堵住（点播放后整窗卡死、连控制条都不响应）。同文件
                // 其它拉流（画质切换 / 详情 / 弹幕）都走 `spawn_background`。
                let detail_slot = self.detail.clone();
                let bvid_reload = d_bvid.clone();
                let (cid_reload, qn_reload) = (d_cid, d_qn);
                let notice =
                    downgrade.then(|| "所选镜像多次失败，本视频已临时改用官方源播放".to_string());
                cx.spawn_background(move |_| {
                    let stream = play_stream_for_qn_with_cdn(
                        &bvid_reload,
                        cid_reload,
                        qn_reload,
                        Some("default"),
                    );
                    match stream {
                        Ok(stream) => {
                            let (v, a) = (stream.dash_video, stream.dash_audio);
                            let (Some(v), Some(a)) = (v, a) else {
                                return PlayerMsg::HealReload(Ok(None));
                            };
                            // 陈旧防护：网络往返期间用户可能已切到别的视频，
                            // 别把上一支视频的流地址写到新详情上。
                            let cur_bvid = detail_slot
                                .lock()
                                .unwrap()
                                .as_ref()
                                .map(|m| m.bvid.clone());
                            if cur_bvid.as_deref() != Some(bvid_reload.as_str()) {
                                return PlayerMsg::HealReload(Ok(None));
                            }
                            update_detail_slot(&detail_slot, |model| {
                                model.dash_video_url = Some(v);
                                model.dash_audio_url = Some(a);
                                model.alt_video_url = stream.alt_video_url;
                                model.alt_audio_url = stream.alt_audio_url;
                                model.current_qn = stream.actual_qn;
                                // 自愈重拉换了流，编码/码率要跟着更新，否则控制栏
                                // 与诊断窗会一直显示上一批流的旧值。
                                model.current_codec = stream.codec;
                                model.current_codec_name = stream.codec_name.clone();
                                model.current_bandwidth = stream.video_bandwidth;
                            });
                            PlayerMsg::HealReload(Ok(notice))
                        }
                        Err(e) => PlayerMsg::HealReload(Err(e)),
                    }
                });
                // 本轮回调到此为止：等后台结果（HealReload）回来重新走 open，
                // 避免拿**旧** URL（刚失效的那批）再开一次流。
                return;
            }
        }
        // 目标流：DASH 双流（本客户端只走 DASH，无 MP4 兜底——用户明确要求
        // 不使用 MP4 直链播放）。
        let Some(primary) = d_dash_video else {
            diag(format!(
                "[play] 无 DASH 视频流 bvid={} detail.play_error={:?}",
                d_bvid, d_play_error
            ));
            // 可见反馈（此前只有一行诊断日志 → 用户看到的是黑屏封面没任何解释）
            self.open_error = Some(
                "这个视频没有可用的 DASH 视频流（可能是会员/地区限制，或解析接口异常）"
                    .to_string(),
            );
            return;
        };
        let Some(dash_audio) = d_dash_audio else {
            diag(format!(
                "[play] 无 DASH 音频流 bvid={} detail.play_error={:?}",
                d_bvid, d_play_error
            ));
            self.open_error =
                Some("这个视频没有可用的 DASH 音频流（解析接口异常，可重试）".to_string());
            return;
        };
        let opened_url = self
            .player
            .try_borrow()
            .ok()
            .and_then(|g| g.as_ref().and_then(|p| p.opened_url().map(String::from)));
        let open_key = format!("{primary}#{dash_audio}");
        if !player_in_error && opened_url.as_deref() == Some(open_key.as_str()) {
            // 已 open 同一地址。**只在用户点过播放时才 play**——effect 可能因
            // 无关重渲染而重跑，进入窗口的 preload 不该被误触发成播放。
            if self.play_requested == 0 {
                return;
            }
            let saved = replay_resume_target(
                self.kernel_state().unwrap_or(PlayerState::Ready),
                self.resume_pos.get(),
                self.play_state.duration,
            );
            // 面板还没挂到内核上 → 不能直接 play（只有声音、画面仍黑）：转成
            // "就绪即播"欠账，面板挂上后由 `resume_when_ready` 补播。
            if !self.surface_attached {
                if saved > 1.0 {
                    self.resume_pos.set(0.0);
                }
                self.defer_play_until_ready(saved, cx);
                return;
            }
            // **内核还在拉流时不排队裸 play**：`pending_play` 会在 bg_open 完成后
            // 从 0 自动开播，抢在续播 seek 之前（真机实测"Ready 后先播 0.4s、
            // 宿主 0.45s 后才 seek 到 69s"）。判据收在 `play_dispatch`（纯函数，
            // 有单测）：Opening + 有续播目标 → 记欠账、起就绪探测链。
            //
            // 旧实现这里只是 `return`，于是"什么时候播"完全取决于**这个 effect
            // 什么时候再跑一次**（或 500ms 采样恰好落在 Ready 之后）——与内核
            // 就绪时刻无关。现在由探测链在内核离开 Opening 的那一拍接手。
            if play_dispatch(self.kernel_state().unwrap_or(PlayerState::Ready), saved)
                == PlayDispatch::DeferUntilReady
            {
                if saved > 1.0 {
                    self.resume_pos.set(0.0); // 目标位转交给欠账（单一真源）
                }
                self.defer_play_until_ready(saved, cx);
                return;
            }
            let Ok(mut guard) = self.player.try_borrow_mut() else {
                return;
            };
            if let Some(p) = guard.as_mut() {
                if saved > 1.0 {
                    self.resume_pos.set(0.0);
                    p.seek(saved);
                }
                p.play();
            }
            return;
        }
        let opened = self.opened_once.get();
        // 已打开过（暂停后再播放）：直接 play，从暂停时刻继续。
        // 同样只在用户点过播放时 play；Error 态不走捷径。
        if !player_in_error && opened {
            if self.play_requested == 0 {
                return;
            }
            let saved = replay_resume_target(
                self.kernel_state().unwrap_or(PlayerState::Ready),
                self.resume_pos.get(),
                self.play_state.duration,
            );
            // 面板还没挂到内核上 → 不能直接 play（只有声音、画面仍黑）：转成
            // "就绪即播"欠账，面板挂上后由 `resume_when_ready` 补播。
            if !self.surface_attached {
                if saved > 1.0 {
                    self.resume_pos.set(0.0);
                }
                self.defer_play_until_ready(saved, cx);
                return;
            }
            // 同上：Opening + 有续播目标 → 交给就绪探测链（不要在 Opening 里
            // 排 pending_play 从 0 起跑）
            if play_dispatch(self.kernel_state().unwrap_or(PlayerState::Ready), saved)
                == PlayDispatch::DeferUntilReady
            {
                if saved > 1.0 {
                    self.resume_pos.set(0.0);
                }
                self.defer_play_until_ready(saved, cx);
                return;
            }
            let Ok(mut guard) = self.player.try_borrow_mut() else {
                return;
            };
            if let Some(p) = guard.as_mut() {
                if saved > 1.0 {
                    self.resume_pos.set(0.0);
                    p.seek(saved);
                }
                p.play();
            }
            return;
        }
        // 防双 open 竞态：open_dash 是异步的（bg_open 后台拉流，慢网 8-13s
        // 常态）。首次 open 仍在 Opening 时本函数会因无关原因重跑 → 走到这里
        // 再次 open_dash → teardown 首个引擎 + 重开（epoch 递增）。teardown 与
        // 在飞的 bg_open 线程竞态是 0xc0000005 闪退的诱因。Opening 中跳过重开。
        //
        // **只判 `Opening` 不够**（这也是 Error 态要挡的原因）：内核状态是异步
        // 回填的，从 `open_dash` 提交成功到 state 变 `Opening` 之间有一段窗口，
        // 而 `state == Error` 时本函数的上面几段还会继续往下走（Error→Opening
        // 是合法转换，重开就是靠它）——于是 poll 的自愈换源与这里的重开路径
        // 可能各提交一次 open_dash。用 `open_in_flight` 把"已提交、尚未收尾"
        // 这段窗口一并封住。
        {
            // try_borrow 防闪退：借用冲突时按"未在 Opening"处理（继续往下走，
            // 下面的 open_dash 用 try_borrow_mut，同样冲突即放弃本轮）。
            let opening = self
                .player
                .try_borrow()
                .ok()
                .and_then(|g| g.as_ref().map(|p| p.state() == PlayerState::Opening))
                .unwrap_or(false);
            if opening || self.open_in_flight.get() {
                diag(format!(
                    "[open] 跳过重开（opening={opening} inflight={}），避免双 bg_open 竞态",
                    self.open_in_flight.get()
                ));
                return;
            }
        }
        // 未 open 过：点击播放 → 立即进入"缓冲中"（覆盖封面，反馈拉流/探测
        // 进度，避免黑屏/封面残留等待无反馈）。open 完成（100ms timer）后清除。
        // 只置 buffering，保留其余字段（position/rate/danmaku_on 等）。
        self.play_state.buffering = true;
        // probe 结果仅作诊断参考（不再参与选源）：probe HEAD 无 cookie 被拒
        // ≠ GET 拒（B 站 CDN 行为），DASH 真失败由 poll 自愈换源兜底。
        let _probe_ok = self
            .url_probe
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|(u, ok)| u == &primary && *ok);
        let (video_target, audio_target): (String, String) = (primary, dash_audio);
        // 记录本批源最早 deadline（视频/音频各自独立签名，取较早者）；
        // 新源 → 允许再次刷新（清 token）。
        //
        // ⚠️ **这两个字段当前只写不读**：判定函数
        // `playback::url_ttl::deadline_ms_expiring` 尚未接进 500ms 轮询，
        // 「到期前 120s 主动重拉」这条链路实际不生效——过期仍靠
        // 「403 → Error → 自愈链重拉」。保留写入是为了将来接线时状态已就位；
        // 状态与原因见 `src/playback/url_ttl.rs` 模块头的「接线状态」。
        self.play_url_deadline_ms.store(
            earliest_deadline_ms(&[&video_target, &audio_target]),
            Ordering::Relaxed,
        );
        self.deadline_refresh_token.store(0, Ordering::Relaxed);
        // 构建自愈候选源：poll 检测 open 失败（state=Error）时按序换源重开。
        // **三跳链**：主源 → 备用（官方直链）→ 兜底镜像。
        {
            let mut sources = self.retry_sources.lock().unwrap();
            sources.clear();
            sources.push((video_target.clone(), Some(audio_target.clone())));
            if let (Some(alt_v), Some(alt_a)) = (&d_alt_video, &d_alt_audio) {
                let alt_pair = (alt_v.clone(), Some(alt_a.clone()));
                if !sources.contains(&alt_pair) {
                    diag("[open] 登记自愈备用源（官方直链）");
                    sources.push(alt_pair);
                }
            }
            if let Some(fb_v) = fallback_mirror_url(&video_target) {
                let fb_pair = (fb_v, Some(audio_target.clone()));
                if !sources.contains(&fb_pair) {
                    diag("[open] 登记自愈第三跳（兜底镜像）");
                    sources.push(fb_pair);
                }
            }
            // 候选链按源质量稳定排序：**原始 PCDN/MCDN 永远垫底**；同类内按
            // host 失败分升序（会话级熔断）。
            sources.sort_by_key(|(v, _)| (is_pcdn_url(v) as u8, host_error_score(v)));
            self.retry_index.store(0, Ordering::Relaxed);
            // 阶梯一的计数一并归零：换了一批新源 → 允许每个源再各给一次
            // "同 URL 重开"的机会（见换源循环处的注释）
            self.same_url_retried.store(false, Ordering::Relaxed);
            self.heal_exhausted.store(false, Ordering::Relaxed);
        }
        self.ended = false;
        // ── 候选链：只用后台备好的（方案 B：整段准备搬出 UI 线程）──
        // `peek_candidates` 是零成本只读查询（进程级缓存）：
        //  * 命中 → 立刻提交 open（用户点播放的常规路径，零等待）；
        //  * 未命中 → 起一条后台准备任务并**本拍不提交**，等 `SourcesReady` 回来
        //    再接上。**绝不在 UI 线程现算**：候选构建含并行 Range 测速，真机实测
        //    667ms，历史实现把它放在这里同步跑，就是"点播放后整块界面空白一下、
        //    然后才恢复"的直接原因。
        // 等待上限见 [`PREPARE_MAX_WAIT_MS`]：到点改用名单顺序开播兜底。
        let prepared = match peek_candidates(&video_target, Some(&audio_target)) {
            Some(p) => p,
            None => {
                // 等待起点只在"第一次发现未备好"时落一次：它衡量的是**这次开播
                // 请求**等了多久，而不是某一条后台任务的年龄（理由见字段注释）。
                let now = wall_now_ms();
                let since = self.prep_wait_since.get();
                let waited = if since == 0 {
                    self.prep_wait_since.set(now);
                    0
                } else {
                    now.saturating_sub(since)
                };
                Self::ensure_sources_prepared(
                    cx,
                    &self.prep_inflight,
                    &video_target,
                    Some(&audio_target),
                );
                if waited < PREPARE_MAX_WAIT_MS {
                    self.play_state.buffering = true;
                    diag(format!(
                        "[open] 候选链后台准备中（已等 {waited}ms / 上限 {PREPARE_MAX_WAIT_MS}ms）→ 本拍只起准备、不提交 open"
                    ));
                    return;
                }
                diag("[open] 候选链后台准备超时 → 按名单顺序开播（不测速兜底）");
                self.prep_wait_since.set(0);
                candidates_without_probe(&video_target, Some(&audio_target))
            }
        };
        // **内核未创建 = 窗口/面板还没就绪 → 本轮不 open。**
        //
        // 刻意**不**在这里就地建内核：`Player::new()` 会**同步创建 D3D11 设备 +
        // 渲染器**，是 UI 线程上的重活。实测把它提前到"窗口首帧还没画出来"的时刻，
        // 会和窗口自身的渲染/布局抢 UI 线程 → 用户看到"先白一下、然后啪地全出来"。
        // 改成等 `on_surface`（Metrics 到了 = 窗口已完成布局）建好内核再回来开流：
        // 界面先渲染出来，用户进窗先看到封面（不是黑屏，见 `cover_backdrop`），
        // 之后转圈等流——和"转圈本来就要等"那段重叠。网络拉流本身是内核后台线程，
        // 不进 UI 线程；这里挪后的只是"建设备 + 提交 open"的**提交时机**。
        // **try_borrow_mut 防闪退**：open_dash 在借用内做阻塞网络 IO，Erika
        // 内部等待时可能泵消息 → 其他回调（渲染/定时器/点击）重入。冲突时放弃
        // 本次 open：opened_ref 未置位，用户再点播放或 poll 自愈会重试。
        let Ok(mut guard) = self.player.try_borrow_mut() else {
            diag("[open] player 正被借用，本次 open 跳过（待重试）");
            return;
        };
        let Some(p) = guard.as_mut() else {
            // 内核还没建（窗口/面板还没布局）→ 本轮不 open，等 `on_surface`
            // 建好内核后由那里的 `maybe_open` 补跑。**这不是错误**：不置
            // `open_error`（旧实现把它当失败，用户会看到莫名奇妙的重试提示）。
            diag("[open] 内核未就绪（窗口/面板未布局）→ 本轮不 open，待 on_surface 补跑");
            return;
        };
        p.pause_rendering();
        // 欠一次 resume：真正的配对恢复在 `open_settled`（100ms 收尾）里，那里
        // 可能因借用冲突 / 定时器注册失败被跳过 → 画面永久冻结。标志由
        // `poll_tick` 兜底补做（见那里的说明）。
        self.pending_render_resume.set(true);
        // qn 决定视频流 read-ahead 档（4K 32MB / 其余 16MB），必须在 open **之前**
        // 按目标画质算出来 —— 见 `video_qn` 字段注释。
        let open_qn = self.video_qn.load(Ordering::Relaxed);
        match p.open_dash_for_qn(&video_target, &audio_target, open_qn, &prepared) {
            Ok(_) => diag("[open] open OK"),
            Err(e) => {
                diag(format!("[open] open 失败: {e}"));
                // 无 MP4 回退（只走 DASH）：提交期失败 → 恢复渲染，由 poll 自愈
                //（state=Error 检测）换源重试同一 DASH。
                p.resume_rendering();
                self.pending_render_resume.set(false);
                return;
            }
        }
        // 提交成功（异步在飞）→ 立刻记"有在飞的 open"，挡住并发的第二次提交
        //（理由见 `open_in_flight` 字段注释）；`open_settled` 收尾时清位。
        self.open_in_flight.set(true);
        // 提交成功 → 清掉上一次的失败原因（否则新一次 open 已经跑起来了，
        // 界面上还挂着上一条"没有可用流"的红字）。
        self.open_error = None;
        // **成功提交后立即置位 `opened_once`**（旧实现拖到 100ms 后的
        // `open_settled` 才置位）。延迟置位留下的窗口里，第一次 open 若在 100ms
        // 内就已不是 Opening，用户快速再点一次播放会**穿过** "已 open 过" 的
        // 捷径与 Opening 检查 → 再走一遍 `pause_rendering` + `open_dash` ——
        // 也就是"teardown 与在飞 bg_open 线程竞态"这个已记录的 0xc0000005
        // 诱因窗口被重新打开。open 已提交（内核进入 Opening）即等价于"open 过"。
        self.opened_once.set(true);
        // 这次开播已经拿到候选并提交 → 等待记账清零（下一次 open 重新计）
        self.prep_wait_since.set(0);
        drop(guard);
        // open 完成（异步）→ 100ms 后收尾：按"用户是否点过播放 / 切换前状态"
        // 决定 play / preload / 保持暂停。
        self.arm_one_shot(cx, Duration::from_millis(100), PlayerMsg::OpenSettled);
    }

    /// open 提交后的 100ms 收尾（原 timer100）。
    fn open_settled(&mut self, cx: &ComponentContext<Self>) {
        self.opened_once.set(true);
        // open 已经有结果了（无论成功/仍 Opening/失败）→ 撤掉"在飞"标记，
        // 允许后续按需重开（Error 自愈、切画质）。
        self.open_in_flight.set(false);
        // **try_borrow_mut 防闪退**：曾出现 "RefCell already borrowed" panic
        //（timer 闭包执行时 player 被另一处借用持有，UI 线程重入）→ 进程 abort。
        //
        // ⚠️ 但**不能就这么丢掉这次 resume**：本方法里那次 `resume_rendering()`
        // 是 `maybe_open` 里 `pause_rendering()` 的**唯一配对**，而 `poll_tick`
        // 在 Ready/Playing 下没有任何 resume —— 直接 return 的后果是
        // **画面永久冻结**（音频照走、画面定格）。改为把"欠一次 resume"记在
        // `pending_render_resume` 上，由 `poll_tick` 在下次成功借用时补做。
        let Ok(mut g) = self.player.try_borrow_mut() else {
            self.pending_render_resume.set(true);
            diag("[timer100] player 正被借用，resume 转交 poll 补做");
            return;
        };
        let Some(pp) = g.as_mut() else {
            self.pending_render_resume.set(true);
            diag("[timer100] 收尾时 player 为 None（内核未建/已释放）→ resume 交探测链/轮询");
            return;
        };
        pp.resume_rendering();
        self.pending_render_resume.set(false);
        // 画质/分P 切换场景：切前播放状态记录在 switch_playing。重开完成后按它
        // play / 保持暂停——切换不递增 req，走 req_atomic 会误判成 preload，
        // 导致"切完不播"。用一次即清。
        let switch_now = self.switch_playing.take();
        // 用户点过播放（实时计数 >0）才真正 play；否则 preload。
        let req_now = self.play_req_atomic.load(Ordering::Relaxed);
        // open 是异步的（后台拉流）：立即返回 Ok 不代表成功。若 bg_open 已失败
        //（状态回填 Error）→ 不能盲目显示"播放中"，交播放轮询自愈换源重试。
        let p_state_now = pp.state();
        // ⚠️ 下面各分支**只改 `is_playing` / `buffering` 两个字段**，绝不用
        // `..PlayState::default()` 重建：`Default` 会把 position/duration/
        // volume/rate/danmaku_on 一起打回初值 —— 换源/切档/自愈后**弹幕开关、
        // 音量、倍速全部跳回默认**（进度条还会归零闪烁）。这与同一函数下面
        // "保留其余字段"的注释是同一条理由，旧代码只在那一个分支做对了。
        if p_state_now == PlayerState::Error {
            diag("[timer100] open 已失败（state=Error），等自愈换源重试");
            self.switch_notice = None;
            self.play_state.is_playing = false;
            self.play_state.buffering = false;
        } else if p_state_now == PlayerState::Opening {
            // **bg_open 未完成（慢网拉流 8-13s 常态）**：此刻 seek()/play() 都
            // 不成立——`seek` 会以 "no media is open" 失败（playback worker 在
            // open 成功那一刻才创建），裸 `play` 只会排成 `pending_play` 从 0
            // 开播。所以把"续播到某个位置 + 播放"记成欠账，交给 **50ms 就绪探测
            // 链**在内核离开 Opening 的那一拍执行（`poll_tick` 仍是兜底）。
            //
            // 旧实现只记欠账、等 500ms 轮询采样：内核 Ready 之后平均白等 250ms
            // 才交出 seek，而 seek 之前那段"等回填字节"（实测 4.98s/5.10s）才是
            // 起播延迟的大头——越早交出，越早开始等。
            let saved = self.resume_pos.get();
            self.resume_pos.set(0.0);
            if saved > 1.0 {
                self.heal_resume_pos_ms
                    .store((saved * 1000.0) as u64, Ordering::Relaxed);
            } else {
                self.heal_resume_pos_ms.store(0, Ordering::Relaxed);
            }
            // 新的一条流 → 上一轮的 seek 记账作废（否则开启"去重"后新流的
            // 第一次续播 seek 会被误判成"已经发过"而跳过）
            self.resume_seek_sent.set(false);
            let debt = switch_now == Some(true) || req_now > 0;
            self.resume_after_heal.store(debt, Ordering::Relaxed);
            diag(format!(
                "[timer100] open 仍在 Opening（bg_open 未完成），委托就绪探测链续播（resume={saved:.1}s switch={switch_now:?}）"
            ));
            // 黑屏期反馈"缓冲中"（转圈），open 完成由 poll 清
            //
            // ⚠️ **不要在这里把 `is_playing` 硬写成 false**（2026-10-06 用户反馈
            // "切换时看到播放按钮暂停、然后又开始播放"）。切换期间内核必然短暂
            // 无画面，但那是**切换中**，不是**已暂停** —— 按钮翻成 ▶ 会被读成
            // "视频自己停了又自己开始"，观感像故障。
            //
            // ⚠️⚠️ **必须用局部量 `switch_now`，不能用 `self.switch_playing.get()`**
            // （2026-10-06 审查抓出：上一版就是这么写的，等于空操作）。
            // 上一行 `let switch_now = self.switch_playing.take();` 已经把槽
            // 取走并置成 `None`，此后再 `get()` **恒为 `None`** → `unwrap_or(false)`
            // 恒 false → 修复从未生效，而那段注释会让后来人以为已经修好。
            //
            // 正确来源就是 `switch_now`（take 的返回值，即"切换前是否在播"）。
            // 失败路径（`StreamFailed`）会自己纠正，不用这里兜。
            self.play_state.is_playing = switch_now.unwrap_or(false);
            self.play_state.buffering = true;
        } else if switch_now == Some(true) {
            // 切画质/分P 前在播放 → 恢复播放（seek 在下文恢复）
            self.switch_notice = None;
            let saved = self.resume_pos.get();
            if saved > 1.0 {
                self.resume_pos.set(0.0);
                pp.seek(saved);
            }
            pp.play();
            self.play_state.is_playing = true;
            self.play_state.buffering = false;
        } else if switch_now == Some(false) {
            // 切画质/分P 前暂停 → 保持暂停（不 preload，避免顶掉暂停态）
            self.switch_notice = None;
            self.play_state.is_playing = false;
            self.play_state.buffering = false;
        } else if req_now > 0 {
            self.switch_notice = None;
            let saved = self.resume_pos.get();
            // 面板还没挂到内核上 → 先欠着：play 会起音频，而画面要等交换链
            // present（面板没挂就没有 Rendering 事件）。把目标位转交欠账，末尾
            // 的 `resume_after_heal` 检查会起就绪探测链，面板挂上后补播。
            if !self.surface_attached {
                if saved > 1.0 {
                    self.resume_pos.set(0.0);
                    self.heal_resume_pos_ms
                        .store((saved * 1000.0) as u64, Ordering::Relaxed);
                }
                self.resume_seek_sent.set(false);
                self.resume_after_heal.store(true, Ordering::Relaxed);
                self.play_state.buffering = true;
            } else {
                if saved > 1.0 {
                    self.resume_pos.set(0.0);
                    pp.seek(saved);
                }
                pp.play();
                self.play_state.is_playing = true;
                self.play_state.buffering = false;
            }
        } else {
            // 进入窗口未点播放 → 预载第一段缓存（不播放），点播放命中缓存秒开。
            // is_playing 保持 false（否则按钮误显示"暂停"，观感像自动播放）。
            self.switch_notice = None;
            pp.preload(Duration::from_secs(60));
            self.play_state.is_playing = false;
            self.play_state.buffering = false;
        }
        drop(g); // 显式结束 RefMut（带 Drop，borrow 会活到作用域末尾）
        // 上面若记下了"等内核就绪再续播"的欠账（Opening 分支），这里起 50ms
        // 就绪探测链：**内核一离开 Opening 就把 seek/play 交出去**，而不是等
        // 下一次 500ms 采样。`arm_open_ready_probe` 需要 `&mut self`，必须等
        // 上面对 `pp` 的借用（`g`）结束后才能调用。
        if self.resume_after_heal.load(Ordering::Relaxed) {
            self.arm_open_ready_probe(cx);
        }
    }
}
// ===================== 开窗入口 =====================

/// 打开播放窗口（点击卡片 / 搜索结果 / 相关视频 → 新窗口播放）。
///
/// 新版 reactor 删掉了 `ReactorWindow` / `WindowHandle`，开窗只能由持有
/// `ComponentContext` 的组件调 `open_window`；而这里是无 ctx 的深层卡片回调，
/// 因此改为入队 `window_bus`（由 app.rs 根组件 tick 消费后
/// `cx.open_window(View::component::<PlayerWindow>(bvid))`）。旧版的"单播放窗口
/// 约束/关闭已有窗口"逻辑随即删除——多窗口由 reactor 原生支持（与
/// `open_live_window` 同款约定）。
pub fn open_player_window(bvid: String) {
    // 只留 diag（照 `window/live.rs` 的做法）：旧实现这里还有一条
    // `eprintln!("[player_window] open_player_window: bvid=…")`，与下面这条
    // 诊断双写——GUI 进程的 stderr 没人看，诊断文件才是可回捞的通道。
    diag(format!("[pw] open begin bvid={bvid}"));
    request(WindowRequest::Player { bvid });
}

// 活着的播放窗句柄登记表。
//
// # 为什么需要它
//
// 点视频的回调（卡片点击、搜索结果、@跳转）都在**深层组件**里，没有
// `ComponentContext`，因此拿不到窗口句柄。而 `WindowRef::replace_root`
// 只在组件生命周期调用期间受理 —— 所以播放窗必须在 `create` 里把句柄
// 登记进来，之后由别的组件在它自己的 `update` 里取用（那才是合法投递时机）。
//
// # 为什么是 thread_local 而不是 static
//
// `WindowRef` 内部是 `Rc<WindowRequestState>`（非 Send/Sync），**存不进 static**
// —— 编译器直接报 `cannot be sent between threads safely`。这与
// `core::window_bus` 的 `WAKER` 是同一个约束、同一处理由。
//
// 而 thread_local 正好对得上：登记（`PlayerWindow::create`）与投递
// （`app.rs` 根组件的 `update`）**都在 UI 线程**。从后台线程调用
// `request_player_window` 是错误用法 —— 那种情况下它读到的是**该线程自己的
// 空槽**，返回 `false`、回退到开新窗，行为安全但单实例约束失效，所以下面那条
// 诊断会把它暴露出来。
// ⚠️ 迁移：新版 reactor **移除了 `WindowRef`**（连同 `replace_root` 的就地换根
// 能力），播放窗口"单实例就地换片"的复用路径因此无法保留 —— 登记表与登记函数
// 一并删除，[`request_player_window`] 退化为恒 `false`（每个请求开新窗）。
// 恢复路径见该函数的说明。

/// 询问"是否已有活着的播放窗愿意就地换片"，供 `app.rs` 在消费
/// `WindowRequest::Player` 时决定复用还是开新窗。
///
/// # 与旧版的区别
///
/// 旧版恒返回 `false`：单实例约束随新版 reactor 的 `WindowHandle` 一起被删掉了
/// （见 [`open_player_window`] 上方那段说明），于是退化成"每个请求都开一个新
/// 播放窗"。代价是**内存随窗口数线性涨**（实测每窗约 250MB），且进程级的内核
/// 诊断槽被多实例共享、数据互相覆盖（2026-10-05 实测：双开时小浮窗显示
/// `缓存 226.9%` —— 分子是上一个视频的字节数）。
///
/// 现在借 reactor 的 `WindowRef::replace_root` 把单实例约束**恢复**了。
///
/// # 死句柄会被主动清掉（2026-10-05）
///
/// 登记表是 `thread_local`，**窗口关闭时不会自动清**（reactor 没有"窗口销毁"
/// 回调）。于是一次典型的用法——"开播放器 → 关掉 → 再点视频"——会让槽里长期躺着
/// 一个已死的 `WindowRef`，每次点视频都拿它去 `replace_root` 然后被拒。
///
/// 后果不只是浪费：旧文案说的是"不在可投递时机"，把**已关闭窗口**误报成
/// **时机问题**（实测日志里连着三条，全是这句误导话术）。所以这里在拿到 `false`
/// 时把槽清空：句柄指向已关闭窗口就是**永久失效**，留着只会让后面每一次的
/// `false` 都带同一个误导性解释。清掉之后"槽空"就诚实地等于"没有可用播放窗"。
///
/// # 返回 `false` 的三种情况
///
/// 1. 还没有播放窗（首次点视频）→ 必须开新窗。**这是常态**，不打点；
/// 2. 登记的播放窗**已关闭**（句柄永久失效）→ 清空登记表后开新窗，打点；
/// 3. 从后台线程调用 → 读到该线程自己的空槽（错误用法，见上），行为安全。
pub fn request_player_window(bvid: String) -> bool {
    if !player_window_alive() {
        return false; // 常态：还没有活着的播放窗 → 由调用方开新窗
    }
    // 换片请求经全局槽转交：播放窗口在 500ms 轮询链里取用（`poll_tick`），
    // 走既有的 `switch_bvid` —— 与"点相关视频换片"完全同一条路径。
    *PLAYER_SWITCH.lock().unwrap() = Some(bvid);
    true
}

/// 播放窗口单实例登记（窗口句柄 + 待换片请求）。
///
/// ⚠️ 迁移：新版界面库移除了 `WindowRef`（连同 `replace_root` 的**就地换根**能力），
/// 无法再把新请求直接塞进已有窗口的根视图。改为两级登记：
/// - `PLAYER_HWND`：窗口原始句柄，只用于 `IsWindow` 判活（窗口关闭后自动失效）；
/// - `PLAYER_SWITCH`：待换片请求，由播放窗口自己的轮询链取用。
///
/// 两者都必须是**进程级**（跨窗口线程可见），所以用 `AtomicIsize` + `Mutex`，
/// 而不是旧版那个只能在 UI 线程读到的 `thread_local`。
static PLAYER_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static PLAYER_SWITCH: Mutex<Option<String>> = Mutex::new(None);

/// 登记播放窗口句柄（由 [`PlayerWindow::create`] 经 `run_window` 调用）。
fn register_player_window(raw: *mut core::ffi::c_void) {
    PLAYER_HWND.store(raw as isize, Ordering::Relaxed);
}

/// 登记的播放窗是否还活着（窗口关闭后 `IsWindow` 立即为假）。
fn player_window_alive() -> bool {
    let raw = PLAYER_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return false;
    }
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::IsWindow;
    unsafe { IsWindow(Some(HWND(raw as *mut _))).as_bool() }
}

// ===================== 工具函数 =====================

/// 画质"自动"档的哨兵值：画质菜单里"自动"项的 qn（真实档位远小于它）。
/// 选中即进自动模式（ABR 接管升降档，不立即切流）。
const AUTO_QN: u64 = u64::MAX;

/// 一次画质档位切换的**来源**：决定该不该改写「自动模式」标志（`auto_qn`）。
///
/// ## 为什么两条来源不能共用一条写 `auto_qn` 的路径（别再合并回去）
///
/// `auto_qn` 是**用户的定规**（"画质由我定" ↔ "交给自动"），只有用户的显式选择
/// 才有资格改写它。而 policy（ABR）的自动升/降档**也必须**走画质切换这条通道
/// ——它同样要重开流、要续播回原位置、要记忆生效档位，所以两者最终都落到
/// [`PlayerWindow::switch_qn_request`]。早先那个函数**无条件**
/// `auto_qn.set(false)`，于是：
/// - 自动降档**一次**之后 `auto_quality` 变 false → `policy::decide` 第 3 步
///   （降档）与第 4 步（升档）的门禁全部失效 → **ABR 从此静默停摆**：网络恢复
///   也不会再自动升回去。用户感知到的正是"自动降过一次画质，之后就再也不自动了"；
/// - 更坏的是它**看起来**像用户的显式选择（同一个 `set(false)` 写入点、同一行
///   代码），排查时极易被当成正常行为放过。
///
/// 所以来源必须显式传进来：手动 → 关自动；policy → 保持原值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QnSource {
    /// 用户从画质菜单里选档（含选「自动」）。
    Manual,
    /// `policy::decide` 产出的自动升/降档。
    Policy,
}

/// 一次画质请求之后 `auto_qn` 应有的新值：`None` = **保持原值**。
///
/// `auto_qn` 的决策全部收敛在这个纯函数里（唯一的写入决策点），便于把
/// "policy 的自动动作绝不关自动模式"固化成单测（见 `auto_qn_tests`）。
fn auto_qn_after_request(qn: u64, source: QnSource) -> Option<bool> {
    // 用户点「自动」：与来源无关，这就是在要求自动模式（policy 不会产出 AUTO_QN）。
    if qn == AUTO_QN {
        return Some(true);
    }
    match source {
        // 用户手动选具体档位 = 明确的用户定规：关掉自动，绝不再自动改画质。
        QnSource::Manual => Some(false),
        // policy 自动升降档：用户没有改过定规，自动模式**保持原值**。
        QnSource::Policy => None,
    }
}

/// 字幕文本色预设（0xRRGGBBAA，Erika 按 `to_be_bytes` 解析 → [R,G,B,A]）。
///
/// 提到模块级是因为**预设色块的回调需要在这里预先构造**（见
/// [`PlayerWindow::create`]）：色块闭包必须捕获自己的色值，属捕获型闭包，
/// 只能靠实例字段缓存拿到跨帧稳定的 `Callback` identity。
const SUBTITLE_COLOR_PRESETS: [(u32, &str); 6] = [
    (0xffff_ffff, "白"),
    (0xfff0_00ff, "黄"),
    (0x00c0_ffff, "青"),
    (0x00cc_00ff, "绿"),
    (0xff66_b2ff, "粉"),
    (0xff99_33ff, "橙"),
];

/// 一次性定时器 ID 分配器（`one_shot_timers` 注册表的稳定键）。
static ONE_SHOT_TID: AtomicU64 = AtomicU64::new(0);

/// 把「值 + 错误串」的 `Res<T>` 转成组件的请求状态。
/// 旧实现的 `MutationState`（Idle/Loading/Success/Error）已由 [`ReqState`] 承接，
/// 后台任务完成消息统一在这里归一。
/// 净荷一律丢弃：`ReqState` 只承载「空闲/进行中/成功/失败」，成功值本身由各自的
/// 后台任务写进 `Arc` 槽（`Ok(Vec::new())` 这类空净荷是各态的真实返回）。
fn req_state<T>(result: Res<T>) -> ReqState<()> {
    match result {
        Ok(_) => ReqState::Success(()),
        Err(e) => ReqState::Error(e),
    }
}

/// 复制文本到剪贴板（分享"复制链接/精确分享"用）。
///
/// 走 PowerShell `Set-Clipboard`：先写 UTF-8 临时文件再读入，规避命令行
/// 引号/中文/换行转义问题。同步等待完成（PowerShell 冷启动约 200ms，可接受）。
/// 返回类型用 `std::result::Result`：`windows_reactor::*` 会遮蔽 `Result` 为
/// 单泛型别名（windows_core::Result），写裸 `Result<(), String>` 会解析失败。
fn copy_to_clipboard(text: &str) -> Result<(), String> {
    let path = temp_dir().join("bili-rs").join("clipboard.txt");
    create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    write(&path, text).map_err(|e| e.to_string())?;
    let cmd = format!(
        "Get-Content -Raw -Encoding UTF8 '{}' | Set-Clipboard",
        path.to_string_lossy()
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &cmd])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// 用默认浏览器打开 URL（explorer.exe 转发给系统默认浏览器，不阻塞）
fn open_browser(url: &str) -> Result<(), String> {
    Command::new("explorer")
        .arg(url)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// 可被 reactor 作用域取消打断的分段睡眠。
///
/// 返回 `true` = 期间检测到取消（调用方应立即放弃后续工作）。
///
/// `CancellationToken` 只能**观测**取消、不能中断已经进入执行的闭包：
/// 一次 10 分钟的整段 `sleep` 会让"关窗后后台线程继续存活并发 API 请求"
/// 照旧发生。切成 250ms 的小段就只是几十次原子标志读，取消延迟 ≤250ms。
fn sleep_or_cancelled(total: Duration, token: &CancellationToken) -> bool {
    const STEP: Duration = Duration::from_millis(250);
    let mut left = total;
    while left > Duration::ZERO {
        if token.is_cancelled() {
            return true;
        }
        let chunk = left.min(STEP);
        sleep(chunk);
        left = left.saturating_sub(chunk);
    }
    token.is_cancelled()
}

/// 当前进程工作集（WS，MB）。FPS 面板挂它测"越用越多"的增长曲线。
fn proc_working_set_mb() -> Option<f64> {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut pmc = PROCESS_MEMORY_COUNTERS::default();
    // SAFETY: pmc 可写且 size 与实际结构大小一致（同一 API 约定）。
    unsafe {
        if GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
        .is_ok()
            && pmc.WorkingSetSize > 0
        {
            return Some(pmc.WorkingSetSize as f64 / (1024.0 * 1024.0));
        }
    }
    None
}

// ---- 播放进度持久化（%LOCALAPPDATA%\bili-rs\progress.json 的简易 KV）----

fn progress_path() -> PathBuf {
    data_dir().join("progress.json")
}

/// 播放进度内存缓存（progress_path 全量 KV 的进程内镜像）。
/// save_progress 由进度心跳（播放中每 5s）与关窗回调调用，load_progress 在
/// 每次换视频时调用——旧实现每次都把整个 progress.json 读回解析再全量重写，
/// 文件随观看历史增长后是 UI 线程上的重复 IO。首次访问读盘一次，之后读走
/// 内存、写仍全量落盘（文件小，写一次成本可控）。
static PROGRESS_CACHE: OnceLock<Mutex<HashMap<String, f64>>> = OnceLock::new();

/// 进度表容量上限。
///
/// 本项目对"进程生命周期内只增不减的长命列表"一律设上限（`api/video.rs` 的
/// `HOST_ERRORS_CAP=256`、`app.rs` 的 `ME_HISTORY_CAP=3000`、
/// `ui/page/search.rs` 的 `SEARCH_MAX_ITEMS=300`）——这张表是"看过的每个视频
/// 一条"，不设限就是无上限增长。
///
/// **到顶整体清空**（而不是逐条淘汰最旧）：与 `core/image_cache.rs` 的
/// `URI_CACHE_MAX` 同样的取舍。这里全是"已看进度"的正缓存（没有"负缓存删掉后
/// 必须重算/重请求"的语义），整体清空最安全也最简单——被清掉的条目下次打开该
/// 视频时进度从 0 开始（等价于"很久以前看过、进度已遗忘"），不会产生错误行为。
const PROGRESS_CACHE_CAP: usize = 4096;

fn progress_cache() -> &'static Mutex<HashMap<String, f64>> {
    PROGRESS_CACHE.get_or_init(|| {
        let map = read_to_string(progress_path())
            .ok()
            .map(|s| {
                s.lines()
                    .filter_map(|line| {
                        let (k, v) = line.split_once('=')?;
                        Some((k.to_string(), v.trim().parse::<f64>().ok()?))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Mutex::new(map)
    })
}

/// 把一条进度写进内存镜像（含容量上限处置）。
///
/// 抽出来是因为两条路径都要它：`save_progress`（同步落盘）与
/// `queue_progress_save`（后台落盘）。**读侧（`load_progress`）只看这份内存
/// 镜像**，所以记忆点必须是同步的，只有磁盘 IO 可以异步。
fn touch_progress_cache(bvid: &str, secs: f64) {
    let mut map = progress_cache().lock().unwrap();
    map.insert(bvid.to_string(), secs.round());
    if map.len() > PROGRESS_CACHE_CAP {
        // 到顶整体清空（理由见 `PROGRESS_CACHE_CAP`），清完把当前这条放回去
        diag(format!(
            "[progress] 进度表达到上限 {PROGRESS_CACHE_CAP}，整体清空重建"
        ));
        let keep_key = bvid.to_string();
        let keep_val = secs.round();
        map.clear();
        map.insert(keep_key, keep_val);
    }
}

/// 把整张进度表**原子落盘**（`progress.json.tmp` → 同名 `rename` 替换）。
///
/// 旧实现是 `std::fs::write(path, 整表)` —— 那是"截断 + 写"，而在 5s 心跳这种
/// 频率下进程随时可能被杀或断电：半写/写空的文件会让**整张进度表损坏**（下次
/// 启动所有进度一起丢），恰好把"5s 落盘防崩溃丢进度"这项保护本身给削弱了。
/// `rename` 在同一卷上是原子的：读到的要么是旧的完整文件，要么是新的完整文件。
fn write_progress_file() {
    let path = progress_path();
    let Some(dir) = path.parent() else {
        return;
    };
    let _ = create_dir_all(dir);
    // 整表序列化：**复用同一个 String 缓冲**（`write!` 到已有缓冲零额外分配）。
    // 旧写法对每一行 `format!` 一次、再 `Vec<String>` + `join` 一次。
    let mut out = String::new();
    {
        let map = progress_cache().lock().unwrap();
        out.reserve(map.len() * 24);
        for (k, v) in map.iter() {
            if !out.is_empty() {
                out.push('\n');
            }
            use std::fmt::Write as _;
            let _ = write!(out, "{k}={v}");
        }
    }
    // 临时文件必须与目标**同目录**（同卷）——跨卷 rename 不是原子操作、且可能失败。
    let tmp = path.with_extension("json.tmp");
    match write(&tmp, out.as_bytes()) {
        Ok(()) => {
            if let Err(e) = rename(&tmp, &path) {
                diag(format!("[progress] 原子替换失败: {e}"));
                let _ = remove_file(&tmp);
            }
        }
        Err(e) => diag(format!("[progress] 写临时文件失败: {e}")),
    }
}

/// 进度落盘的专用后台写线程（首次用到时启动一次，进程生命周期内常驻）。
struct ProgressWriter {
    /// true = 有还没落盘的修改
    pending: Mutex<bool>,
    /// 唤醒写线程（避免定时轮询）
    signal: Condvar,
}

static PROGRESS_WRITER: OnceLock<&'static ProgressWriter> = OnceLock::new();

fn progress_writer() -> &'static ProgressWriter {
    PROGRESS_WRITER.get_or_init(|| {
        let writer: &'static ProgressWriter = Box::leak(Box::new(ProgressWriter {
            pending: Mutex::new(false),
            signal: Condvar::new(),
        }));
        // 线程体只做落盘；写失败由 `write_progress_file` 内部打诊断，不 panic。
        let spawned = Builder::new()
            .name("progress-writer".to_string())
            .spawn(move || progress_writer_loop(writer));
        if let Err(e) = spawned {
            diag(format!("[progress] 后台写线程启动失败（退回同步写）: {e}"));
        }
        writer
    })
}

fn progress_writer_loop(writer: &'static ProgressWriter) {
    loop {
        let mut pending = writer.pending.lock().unwrap();
        while !*pending {
            pending = writer.signal.wait(pending).unwrap();
        }
        *pending = false;
        drop(pending);
        // 合并窗口：紧邻的两次请求（如"心跳 + 关窗"）合并成一次落盘。
        // 心跳本身 5s 一次，这个 300ms 只影响突发场景，延迟落盘完全可接受
        //（关窗/切视频走的是同步 `save_progress`，不等这条链）。
        sleep(Duration::from_millis(300));
        write_progress_file();
    }
}

/// 进度心跳（播放中每 5s）：**只更新内存镜像 + 让后台线程落盘，UI 线程零磁盘 IO**。
///
/// 用户可感知的收益：旧实现每 5s 在 UI 线程做 `create_dir_all` + 写临时文件 +
/// `rename`（磁盘慢/杀软扫描 `%LOCALAPPDATA%` 时是 1-10ms 的整窗卡顿），而
/// UI 线程同时还在驱动视频渲染（`SwapChainPanelEvent::Rendering` 与它同源）。
/// 正确性不打折：内存镜像同步更新（`load_progress` 立刻可见），进程若随后被杀，
/// 丢失的也只是"最多 5s 的进度"——与旧实现的丢失窗口一致。
fn queue_progress_save(bvid: &str, secs: f64) {
    touch_progress_cache(bvid, secs);
    let writer = progress_writer();
    *writer.pending.lock().unwrap() = true;
    writer.signal.notify_one();
}

/// 同步保存播放进度（**关闭播放窗口 / 切换视频**时调用）。
///
/// 这两条路径之后进程可能立刻退出（关窗退出）或详情被清空，必须当场写盘——
/// 异步版本会丢最后一次。心跳走 [`queue_progress_save`]。
fn save_progress(bvid: &str, secs: f64) {
    touch_progress_cache(bvid, secs);
    write_progress_file();
}

/// 读取播放进度（走内存缓存，零磁盘 IO）
fn load_progress(bvid: &str) -> f64 {
    progress_cache()
        .lock()
        .unwrap()
        .get(bvid)
        .copied()
        .unwrap_or(0.0)
}

// ---- 画质记忆（码率需求表已移至 player::policy::qn_demand_bps）----

fn last_qn_path() -> PathBuf {
    data_dir().join("last_qn.txt")
}

/// 保存上次生效画质（诊断记录：手动切换或自动降档后写入）。
/// 画质初始选择已改由偏好（playback_pref）驱动，此文件仅留作观测。
fn save_last_qn(qn: u64) {
    let path = last_qn_path();
    if let Some(parent) = path.parent() {
        let _ = create_dir_all(parent);
    }
    let _ = write(&path, qn.to_string());
}

// ---- FPS 面板共享计数 ----
//
// `UI_FRAMES` / `TICK_US` / `FULLSCREEN_ON` 三个进程级 static 已全部移除：
// - 帧计数与 tick 耗时挪进 `PlayerWindow`（`ui_frames` / `tick_us`，见字段注释：
//   进程级 static 下两个播放窗口的帧计数会合流、FPS 面板互相污染）；
// - `FULLSCREEN_ON` 是**只写不读的死字段**（旧唯一写入点是已删除的
//   `apply_fullscreen`，全文没有任何读取点：全屏状态真源是 `self.fullscreen`，
//   Win32 窗口样式由 `apply_window_fullscreen` 直接下发，控制条文案读的
//   也是渲染期快照）。旧注释宣称"控制条/渲染路径共用它"是不成立的，
//   已连同字段一起删除。

/// 当前时间戳（ms）
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 墙钟当前时间戳（ms）。当作用域内 `now_ms` 已被（策略用的）`u64` 值遮蔽时，
/// 用本函数取墙钟，避免 `now_ms()` 被局部变量遮蔽导致编译失败。语义等同
/// [`now_ms`]，仅用于区分命名。
fn wall_now_ms() -> u64 {
    now_ms()
}

/// 策略子系统专用的单调时钟（ms）。与 [`now_ms`] 的墙钟不同：它基于/// `Instant`，不受系统时间跳变（NTP 大幅校时、用户手动改时间、跨夏令时）
/// 影响。所有用于「间隔测量」的策略锚点（`source_opened_at_ms`、
/// `*_GROWTH_MS`、`LAST_SEEK_AT`、各冷却时间戳）都必须走这个时钟，否则
/// 墙钟前跳会把 `stalled_sec` / `since_*` 一并放大，误触发换 host / 重开，
/// 或让 `seek_lock` 判定错乱。
///
/// 基准在进程内首次调用时固定（进程启动附近），返回「自基准起的毫秒」。
/// 其数值很小（进程运行秒数），但各锚点用 `saturating_sub` 取间隔、且以
/// `0` 表示「从未」哨兵值，与墙钟语义一致，无需改动判据。
fn policy_now_ms() -> u64 {
    use std::sync::OnceLock;
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis() as u64
}

/// 内核状态 → 稳定编码（状态转换打点用：静态位存 u8 而非枚举，
/// 便于跨轮询比较；PlayerState 无 Copy 语义，编码后 swap 零分配）。
fn perf_state_code(s: PlayerState) -> u8 {
    match s {
        PlayerState::Idle => 0,
        PlayerState::Opening => 1,
        PlayerState::Ready => 2,
        PlayerState::Playing => 3,
        PlayerState::Paused => 4,
        PlayerState::Stopped => 5,
        PlayerState::Closed => 6,
        PlayerState::Error => 7,
    }
}

/// 状态编码 → 可读名（转换打点的 prev→cur 显示）。
fn perf_state_name(code: u8) -> &'static str {
    match code {
        0 => "Idle",
        1 => "Opening",
        2 => "Ready",
        3 => "Playing",
        4 => "Paused",
        5 => "Stopped",
        6 => "Closed",
        7 => "Error",
        _ => "?",
    }
}

/// 当前 WiFi SSID（网络标识；非 WiFi/无权限返回 None）。
/// 用户要求"网络名变化 → 自动重新测速评估"：SSID 变化说明网络环境切换
/// （换 WiFi/热点/恢复），重置 ABR 冷却让画质立即按新网络的实测带宽
/// 重新评估（est_bps 由 Erika 源实时估算，2s 内跟上新网络）。
fn current_ssid() -> Option<String> {
    use windows::Networking::Connectivity::NetworkInformation;
    let profile = NetworkInformation::GetInternetConnectionProfile().ok()?;
    let details = profile.WlanConnectionProfileDetails().ok()?;
    let ssid = details.GetConnectedSsid().ok()?;
    let s = ssid.to_string_lossy();
    if s.is_empty() { None } else { Some(s) }
}

/// 全屏/控制条/渲染尺寸诊断日志（追加写临时文件；每次测试前清空，
/// 用于定位"全屏播放闪一下后视频只占左上角（L 型空白）"与"控制条
/// 全屏下常态显示"两个问题的根因）。
/// 写入走 main.rs 的异步日志线程（文件句柄常驻复用）——本函数挂在
/// pointer_moved / 1s tick 等高频路径上，旧版每次打开/关闭文件是输入
/// 链路上的同步 IO。
fn diag_log(msg: &str) {
    diag_file(temp_dir().join("bili-rs-fullscreen.log"), msg);
}

/// 控制条"最后交互"时间戳（ms）：视频区/控制条的 pointer_moved 刷新。
/// 时钟：**单调钟** `policy_now_ms()`（读写在 ControlsActivity / ControlsExit /
/// controls_tick 三处，全部统一），间隔测量不能走墙钟（回拨会让差值饱和成 0 →
/// 判定"刚交互过"→ 控制条永不自动隐藏）。
///
/// **实例字段**（`controls_last_active_at`）：进程级 static 下，在 A 窗口移动
/// 鼠标会刷新时间戳，B 窗口的 `controls_tick` 读到 `idle < 3s` → B 的控制条
/// （190 alpha 黑底那一层）**永不自动隐藏**。
// ⚠️ 多窗口共享状态清单（本项目允许同时开多个播放窗口，见
// `open_player_window` 注释——旧版"单播放窗口"约束已随新版 reactor 删除）。
// 判据是"进程级复用会不会破坏**功能或判定**"：会的一律挪进 `PlayerWindow`
// 实例字段，不会的（只是观感/节流）保留 static。
//
// **已挪进实例字段的**（进程级会让两个窗口互相破坏功能或判定）：
//   - `poll_last_key`：进程级会让两个窗口互相压制 `play_state` 写入；
//   - `prev_playing`：进程级会让第二个窗口永不写 `source_opened_at_ms` →
//     `since_open_sec` 恒 0 → 自动策略（换 host / 升降档 / 慢网提示）对该
//     窗口**永久失效**；
//   - `last_video_dl` / `last_audio_dl` / `last_video_growth_ms` /
//     `last_audio_growth_ms`：进程级会让停滞判定在窗口之间跨流比较
//     （`downloaded_bytes > 上次` 比的是别的窗口的数字）；
//   - `last_source_switch_ms` / `last_upshift_ms`：进程级会让一个窗口的动作
//     重置另一个窗口的冷却；
//   - `last_preload_dl` / `last_preload_growth_ms` / `last_preload_switch_ms`：
//     预载期停滞自愈的同款基线；
//   - `ended_marked`：进程级会让第二个窗口的"播放结束"被吞（不弹结束横幅）；
//   - `controls_last_active_at`：进程级会让一个窗口的鼠标移动把另一个窗口的
//     控制条**按在屏幕上永不隐藏**；
//   - `last_value_at` / `last_shown_pos` / `drag_active` / `last_prog_*` /
//     `last_seek_*`：**会直接串台执行 seek** —— A 窗口拖进度条后 `value_age`
//     被压低，B 窗口 tick 读到 `dragging=true` → B 的 `shown_pos` 取 A 的值；
//     A 松手 600ms 后 `drag_active.swap(false)` 被谁先跑谁消费，于是可能**对 B
//     执行 `seek(A 的位置)`**；
//   - `last_report_at` / `last_progress_save_ms`：15s 服务端上报与 5s 本地
//     心跳的节流锚点被对方重置 → 同时开两个窗口时只有一个能上报 →
//     **另一个视频在 B 站云历史里的进度缺失**（正是这条上报要修的"我的页
//     历史永远空"）；
//   - `fps_last_*` / `ui_frames` / `tick_us`：两个窗口交替 swap 会偷走彼此的
//     差分基线 → 后跑的窗口显示"视频 0 fps""0.00 MB/s"。
//
// **仍是进程级 static 的**（下面这些只剩纯诊断节流，被对方重置只是少打几条
// 日志、不影响任何判定）：`LAST_NET_DIAG_AT` / `HOLD_BEATS` / `LAST_SSID_*` /
// `LAST_POLL_STATE` / `LAST_DRAGTIP_LOG_AT`。

/// 进入真全屏前的窗口样式与外框（Win32 原值，退出时原样恢复）。
struct SavedWindowFrame {
    style: isize,
    rect: windows::Win32::Foundation::RECT,
}

/// 「铺满窗口」按钮的状态迁移：返回 `(fullscreen, panel_collapsed)`。
///
/// 真全屏下这个按钮是"还原"：先退出全屏，再按请求值决定侧栏是否收起。
/// 非全屏时它只改侧栏，窗口样式一律不碰。
fn panel_collapse_transition(fullscreen: bool, on: bool) -> (bool, bool) {
    if fullscreen {
        // 全屏下这个按钮是"切到铺满窗口"：退出全屏并收侧栏；
        // 再点一次（此时已是非全屏）才展开。
        (false, true)
    } else {
        (false, on)
    }
}
// ===================== 500ms 播放轮询 =====================
//
// 旧实现是 `DispatcherTimer::new(500ms, 闭包)`；新版由 `Msg::Poll` 自唤醒链驱动
// （`arm_poll` → `set_timeout` → `update` → `poll_tick` → `arm_poll`），
// 闭包里的全部状态从 `self` 字段读，状态回写也落回字段。

/// seek 后进度条位置锁定时长（ms）。seek 命令异步执行、播放器从目标前关键帧
/// 追赶，期间 position 仍是旧值——锁定显示 seek 目标避免"拖拽跳回"；播放器
/// 追上目标或超时后解除（超时兜底：seek 失败/慢网络时不会卡死在目标显示）。
const SEEK_LOCK_MS: u64 = 8000;

/// 拖动进度条后判定「松手」所需的**值变化静止时长**（ms）。
///
/// # 为什么这个数字必须是短常量，而不是 600
///
/// 旧实现把松手判定完全交给 `poll_tick`（500ms 自唤醒链），判据是"`Slider`
/// 值变化停顿 > **600ms**"。松手的物理时刻与那条 500ms 链的**相位完全无关**，
/// 于是"松手 → 真正下发 seek"要等 `600ms + 0~500ms`，**最坏 1.1 秒**。
///
/// 真机实测（`[drag]` → `[perf][CLIENT][seek]`，16 次全部一一对应同值）：
/// 627 / 672 / 673 / 713 / 774 / 810 / 823 / 835 / 880 / 898 / 902 / 932 /
/// 939 / 954 / 1054 / 1068 / 1073 ms —— **均值 ≈ 880ms**，与理论区间
/// [600, 1100] 完全重合。这段时间画面完全不动，用户看到的就是
/// **"松手了还不动"**。
///
/// 现在配合 [`PlayerWindow::arm_drag_release`]：每次值变化都续期一个短定时器，
/// 拖动一停就立刻催一次 `Poll`，判定在同一拍内满足。等待从"随机相位"变成
/// **有界的 ≈200ms**。
///
/// **取 180 而不是更小**：抵消 `Slider` 值流里偶发的重复/回摆（实测
/// `[drag]` 间隔 p90=45ms），避免把"手指微抖"误判成松手而提前 seek；同时仍远
/// 小于人的可感知阈值（约 100~200ms 才开始觉得"顿"）。
///
/// 注意它**不改变合并语义**：拖动全程依然一次 seek 都不发，只发停稳后的那一次
/// （与旧行为一致，这是"合并"不是"丢弃"）。
const DRAG_RELEASE_IDLE_MS: u64 = 180;

/// 「内核就绪探测」的周期（ms）。
///
/// # 为什么需要它（而不是复用 500ms 轮询）
///
/// 起播链里**等字节**的那一段（open 读流信息 ≈ 0.9MB，seek 回填到目标 ≈ 一个
/// GOP）都是"要么不动、一动就是几百毫秒到几秒"的整块等待，而把它**发起**的时刻
/// 却取决于宿主什么时候采样到"内核已 Ready"：
///
/// * 旧实现只有 500ms 的 `poll_tick` 一个采样点 → `seek` 平均晚 250ms、最坏
///   500ms 才交给内核（真机实测"Ready 后先播 0.4s 才纠偏到 69s"就是这一拍）；
/// * 而这段时间内核**已经没有别的事可做**（Ready 就是"流信息读完、解码器建好"）。
///
/// 50ms 是"人手感觉不到的粒度"：比一帧还短、比 500ms 采样相位的期望偏差小一个
/// 数量级，同时把探测链的代价压到可忽略（每拍只做一次
/// `try_borrow` + `state()` 读取，`state()` 是一次 mutex 短锁，不碰网络/渲染）。
///
/// ⚠️ **不复用 `PlayerMsg::Poll`**：那条 500ms 链上挂着策略采样（ABR 升降档）、
/// 诊断打点、停滞判定等按**固定周期**取样的逻辑，重排它的相位会让那些采样频率
/// 翻倍（文件里多处注释都钉着这条约束）。探测链只做一件事：内核一离开
/// `Opening` 就把续播/播放交给内核，然后自己停掉。
const OPEN_READY_PROBE_MS: u64 = 50;

/// 起播缓冲门槛的**兜底放行**时长（ms）：窗口始终不够 1 秒码率时，等满这么久
/// 就按"先播起来"放行（理由与取值见 `resume_when_ready` 的注释——8 秒的旧值
/// 在真机上换来的是 8 秒黑屏）。
///
/// 原是 `poll_tick` 里的局部常量；`resume_when_ready` 抽出来给"就绪探测"共用
/// 之后，它必须与那段逻辑同处一个作用域，故上移到这里。
const GATE_FALLBACK_MS: u64 = 2_500;

/// **候选链后台准备的等待上限**（ms）：超过它就按"不测速的名单顺序"开播。
///
/// 口径是**"这次开播请求从发现候选未备好起等了多少"**（`prep_wait_since`），不是
/// 某一条后台任务的年龄——否则"准备完但缓存键对不上"的极端情形下会反复起新任务、
/// 每次都"刚开始等"，open 永远卡在"缓冲中"。
///
/// 为什么必须有上限：候选链的准备（`playback::prepare_candidates`）在后台线程上跑，
/// 正常很快。但任务可能**永远不回来**——窗口退休时 reactor 的作用域取消会把在飞的
/// 后台任务连同它的完成消息一起丢掉。没有上限，那个视频就卡在"候选永远没备好"，
/// 等于把"能播"变成了"播不了"；有它，最坏情况退化成"用名单顺序开播"（顺序未必
/// 最优，但一定播得出来）——与 `prefs::net_adaptive` 种子探测的 `SEED_TOTAL_MAX_MS`
/// 同一条原则。
///
/// **数值从 [`playback::PREPARE_WORST_CASE`] 推导，不要在这里另写一份。**
///
/// 旧实现硬写 `4_000`，而它的依据是"两条候选链**并行**、单条探测超时 2s"。
/// 两处假设一漂就出事：当时 `prepare_candidates` 里视频链与音频链其实是**串行**
/// 的，最坏 2s + 2s = 4s **恰好顶死**这个上限 —— 慢 CDN 上准备几乎必然被判超时、
/// 测速白做、每次都退回名单顺序。这不是"慢一点"，是测速在慢网下**等于没做**，
/// 而且没有任何报错。
const PREPARE_MAX_WAIT_MS: u64 = PREPARE_WORST_CASE_MS + GATE_FALLBACK_MS;

/// 候选链的记账键：视频 +（可选）音频两条 **base URL（含签名）**。
///
/// 用它做 in-flight 去重的键（见 `PlayerWindow::prep_inflight`）：签名一变
/// （重拉过 `play_url`）就是另一批候选，旧任务的结果不再适用，键自然不匹配。
fn prepared_key(video: &str, audio: Option<&str>) -> String {
    match audio {
        Some(a) => format!("{video}#{a}"),
        None => video.to_string(),
    }
}

/// 续播 seek 的**发射判据**（纯函数，单测锁定）。
///
/// 三种输入，三种结论：
/// * `target_ms <= 1000`（首帧附近）→ **不发**：为 1 秒的位移付一次完整的
///   解码器 flush + 关键帧回退 + 丢帧追帧，得不偿失（与既有语义一致）。
/// * `force`（播放中纠偏：位置真的落在别处）→ **必须发**，去重让位。
/// * 本次续播会话里已经为同一个目标发过 `seek` → **不再发**：Erika 的 playback
///   worker 顺序消费命令（`begin_playback_command_execution` 只丢弃**比已执行
///   序号更旧**的命令），第二个 seek 不是"去重命中"而是**再排一次队**，会在
///   第一个的预滚（实测约 5.1s，见父任务归因）跑完之后从头再做一遍。
fn resume_seek_action(target_ms: u64, already_sent: bool, force: bool) -> bool {
    target_ms > 1000 && (force || !already_sent)
}

/// 内核 `Opening` 期间"能不能把 play 直接交给内核"的判据（纯函数，单测锁定）。
///
/// `play()` 在 `Opening` 下**不会失败**——Erika 会把它排成 `pending_play`，
/// bg_open 一完成就**从 0 开播**（core.rs `bg_open_ok` 末尾消费 pending_play）。
/// 于是有了续播目标时，这一下 play 抢在续播 seek 之前：真机实测 "Ready 后从 0
/// 播了 0.4s，宿主才 seek 到 69s"，白播的帧数虽然只有 4 帧，**代价却是把 seek
/// 推后了 0.45s**。
///
/// 所以：`Opening` + 有续播目标 → 不能现在 play，改记欠账等就绪（见
/// [`PlayerWindow::defer_play_until_ready`]）；其余情况（Ready/Paused/Playing/
/// Error/Stopped，或没有续播目标）照旧立刻 play。
/// **重开/续播的目标位置**：贴着结尾（或已 Stopped）一律归零。
///
/// # 为什么需要（真机实测症状）
///
/// 17 秒视频播完（`state=Stopped`、pos=17.11）后点播放，日志：
///
/// ```text
/// [open-effect] 放行 → open
/// [poll] pos=0.38 state=Playing          ← 内核确实从头播了
/// [pos] 内核 pos=17.0s play_state.pos=17.0  ← 宿主显示/续播位还钉在结尾
/// ```
///
/// 用户看到的是「从头播一下 → 啪跳到结尾」。根因是**把结尾位置当成了续播位**：
/// 「继续上次播到哪」在 `pos == duration` 时语义上等于「从头播」，而旧实现
/// 直接把 `pos` 当续播位传下去。
///
/// 两条归零条件都要：
/// - `state` 是 `Stopped` —— 内核已经到 EOF，没有任何可续之处（Erika 的
///   `PlayerState` 没有单独的 `Ended` 变体，播完就是 `Stopped`；`Idle`/`Closed`
///   同样无位置可续，但它们走的是另一条 open 路径，不归这里管）；
/// - `pos` 距时长不足 [`REPLAY_TAIL_SECS`] —— 即便内核还没报 Stopped，贴着
///   结尾的 seek 也只会立刻再触发一次 EOF（用户看到「点一下就结束」）。
fn replay_resume_target(state: PlayerState, pos: f64, duration: f64) -> f64 {
    if state == PlayerState::Stopped {
        return 0.0;
    }
    if duration > 0.0 && pos >= duration - REPLAY_TAIL_SECS {
        return 0.0;
    }
    pos
}

/// 距结尾多少秒以内就算「贴着结尾」。1.5s：短于人对"播完了"的主观确认时间，
/// 又宽于单帧（0.033s）与常规 seek 粒度。
const REPLAY_TAIL_SECS: f64 = 1.5;

/// 停滞秒数的**展示**形态（仅日志用，不参与任何判据）。
///
/// `stalled_sec` = 距上次字节增长过了多少秒。整片缓冲完之后字节永远不再增长，
/// 于是这个值 1:1 跟墙钟无界增长 —— 语义上像"停滞了很久"，实际完全正常。
/// 这种情况打 `∞`，让"已下完"和"链路死了"在字面上就分得开。
fn stall_label(side: &policy::StreamSide) -> String {
    if side.whole_file_cached {
        "∞".to_string()
    } else {
        format!("{:.0}s", side.stalled_sec)
    }
}

fn play_dispatch(state: PlayerState, resume_target_secs: f64) -> PlayDispatch {
    if state == PlayerState::Opening && resume_target_secs > 1.0 {
        PlayDispatch::DeferUntilReady
    } else {
        PlayDispatch::Now
    }
}

/// [`play_dispatch`] 的结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlayDispatch {
    /// 现在就把 play 交给内核
    Now,
    /// 内核还在拉流且有续播目标：记欠账，等内核就绪（先 seek 再 play）
    DeferUntilReady,
}

/// hover 归属状态迁移（纯函数，单测锁定）：进入 → 归属该卡；离开 → **仅当
/// 当前归属仍是该卡**才清空，否则保持原样。
///
/// 为什么必须带卡身份：指针从 A 卡移到 B 卡时，A 的 `exited` 与 B 的 `entered`
/// 到达顺序不保证（快速划过时可能 B 先亮、A 的退出事件才到）。不带身份的
/// 清空（`None` 载荷）会把 B 的新归属误清，表现为"划过一张卡、高亮全灭"。
fn hover_owner_after(slot: Option<&str>, bvid: &str, hovered: bool) -> Option<String> {
    if hovered {
        Some(bvid.to_string())
    } else if slot == Some(bvid) {
        None
    } else {
        slot.map(str::to_string)
    }
}

/// 这张卡当前是否处于 hover（纯函数，单测锁定）：归属 == 本卡 bvid。
fn card_hovered(slot: Option<&str>, bvid: &str) -> bool {
    slot == Some(bvid)
}

/// 卡片列表的稳定 key（纯函数，单测锁定）：key = bvid，**不含列表位置**。
///
/// 掺索引的 key（`"{bvid}-{i}"`）在列表项增删时会让后段 key 全变 → 原生控件
/// 重建、hover 状态跟着抖——正是仓库记过的"索引漂移 → hover 高亮错位"坑。
/// 唯一性由调用侧的数据去重保证（空 bvid 过滤 + 首次出现保留，见
/// `related_list` / `ended_overlay`）。
fn stable_hover_key(bvid: &str) -> String {
    bvid.to_string()
}

/// 位置冻结判据：相邻两个 500ms tick 之间位置前进超过此值（ms）即视为
/// "在播"。150ms/tick ≈ 0.3× 速度以下才算冻结——正常播放每 tick 前进
/// ≈500ms，低倍速（0.5×）也是 250ms，均不会被误判。
const STALL_MOVE_MS: u64 = 150;

/// 「缓冲中」转圈：播放位置连续冻结多少个 500ms tick 才显示。
///
/// 取 2（≈1s）而不是 1（≈500ms）：
/// · `poll_tick` 的采样分辨率就是 500ms，"冻结 1 tick"只说明真实停顿刚过
///   500ms，这种量级就把转圈闪出来，观感仍是用户抱怨的"时不时转一下"；
/// · `stall_last_pos_ms` 的初值（`u64::MAX`）会让播放后的**第一个** tick
///   记成"没推进"，阈值 2 天然把这笔伪计数过滤掉。
///
/// 真的停住时 1s 内即点亮（远快于 policy 的 `REOPEN_FREEZE_TICKS`＝40 tick
/// / 20s 重开兜底），不会出现"卡住了却没有任何反馈"。
const BUFFERING_FROZEN_TICKS: u32 = 2;

/// 是否显示「缓冲中」转圈（纯判据，单测直接覆盖）。
///
/// **显示**（两条同时成立）：
/// 1. `playing`：内核状态是 `Playing`——用户暂停 / 已结束 / 未开播一律不转圈
///    （与内核 `update_source_wait_buffering` 的"暂停不报等待"一致）；
/// 2. `frozen_ticks >= BUFFERING_FROZEN_TICKS`：播放位置真的不推进了。引擎真的
///    进入 buffering 时会**暂停播放时钟**（`VideoPlaybackEngine::begin_buffering_at`
///    → `clock.pause`），宿主读到的 `p.position()`（`Player::current_media_time`
///    → `playback_clock`）随之冻结——所以"位置冻结"就是"画面真的停了"。
///
/// **不显示**：源侧 `transient_wait` 为真但位置仍在推进（预读桶 / 解码队列里
/// 还有数据，画面照常播）。那只是"某个源槽这次读字节失败、正在重试"，不是卡住；
/// 每个源槽各自独立（video=0 / audio=1），音频槽等待也不该让整屏转圈。
fn buffering_spinner_visible(playing: bool, frozen_ticks: u32) -> bool {
    playing && frozen_ticks >= BUFFERING_FROZEN_TICKS
}

/// UI 线程在一个采样周期内被渲染 tick 吃掉的百分比（纯函数，单测覆盖）。
///
/// # 为什么这个数字是"跟手度"的唯一直接指标
///
/// 宿主把视频合成挂在 WinUI 的 `CompositionTarget::Rendering` 回调上
/// （`reactor\src\native\winui\mod.rs` 的 `CompositionTarget::Rendering` →
/// `SwapChainPanelEvent::Rendering` → 本文件的渲染观察闭包 → `Player::tick()`）。
/// 而那个线程**同时**服务窗口消息：`WM_MOVING` / `WM_SIZING` / `WM_NCLBUTTONDOWN`
/// —— 也就是拖窗口、拖边框缩放、最大化/最小化、以及所有鼠标输入。
///
/// 所以"窗口操作跟不跟手"只由这一个比值决定：
///
/// ```text
/// UI占用 = Σ(每拍 tick 耗时) / 采样周期
///        = tick 次数 × tick 均值 / 1000ms
/// ```
///
/// 经验判读（120Hz 屏，一帧预算 8.33ms）：
///   * **< 25%**：窗口操作跟手，输入延迟无感；
///   * **25% ~ 60%**：能感觉到轻微滞后，拖拽边缘不如系统窗口利落；
///   * **> 80%**：鼠标消息只能挤空隙，拖拽/缩放/最大化明显发涩
///     —— 真机证据里的 `n=61 avg=15.52ms` 就是 94.6%，正是被投诉的状态。
///
/// `tick_count = 0`（暂停、空闲跳过）返回 0，不产生除零。
fn ui_busy_percent(tick_count: u64, tick_avg_ms: f64) -> f64 {
    (tick_count as f64 * tick_avg_ms) / 10.0
}

impl PlayerWindow {
    /// 本 tick 需要在本方法返回后（player 借用释放后）执行的外部动作。
    /// 画质/分P 切流走 `switch_*_request`，它们自己拿 `&mut self` 与 `cx`
    /// 重新同步换源，不能嵌在 player 的 `RefMut` 借用里调用（借用冲突）。
    /// 自愈候选耗尽后重拉 play_url 的最小间隔（ms）：见 heal_reload_at 的说明。

    fn poll_tick(&mut self, cx: &ComponentContext<Self>) {
        // 单实例换片：另一个窗口把请求写进了全局槽 → 走既有的 `switch_bvid`
        //（与"点相关视频换片"完全同一条路径）。**必须放在最前**：下面几处
        // `try_borrow_mut` 冲突时会直接 return，塞在后面会让"点了卡片没换片"
        // 变成随机现象。
        if let Some(bvid) = PLAYER_SWITCH.lock().unwrap().take() {
            self.switch_bvid(bvid, cx);
        }
        // 弹幕合并设置变更 → 用内存里的原始弹幕重算（改完设置**立刻生效**）。
        // 必须放在任何 `try_borrow_mut` 之前：下面几处借用冲突时会直接 return，
        // 把这段塞在后面会让"改完设置没反应"变成随机现象。
        if self.danmaku_merge_rev.get() != merge_rev() {
            self.refeed_danmaku(cx);
        }
        // 屏蔽规则变更（设置页的规则编辑框）→ 重读磁盘并重下发给内核。与上面
        // 完全相同的位置约束：必须在任何 `try_borrow_mut` 之前，否则借用冲突
        // 那一轮会把"改完规则没反应"变成随机现象。
        if self.danmaku_rule_rev.get() != block_words_rev() {
            self.apply_danmaku_rules_from_disk();
        }
        // 面板尺寸遗留待办：`on_surface_resize` 只在**借用冲突**时会把尺寸塞回
        // `pending_size` 直接返回（内核状态已不参与判定，见那里的说明）。没有重试
        // 的话交换链会停在创建时的 960x540（诊断日志 `[size-diag] backbuffer=960x540`
        // 即此症），而视频面板实际更大 —— 画面只渲染在左上角一小块 / 被拉伸裁切。
        // 轮询里补做（无 pending 时零开销，`on_surface_resize` 内部自己判定是否可执行）。
        if self.pending_size.get().is_some() {
            self.on_surface_resize();
        }
        // try_borrow_mut 防闪退（同 timer100：UI 线程重入 borrow 冲突会
        // panic abort）。冲突时跳过本轮（位置/自愈等下轮，罕见场景）。
        let Ok(mut guard) = self.player.try_borrow_mut() else {
            return;
        };
        // 本 tick 产出的画质切换请求（policy 的降/升档动作）：0 = 无。
        let mut qn_action: u64 = 0;
        {
            let Some(p) = guard.as_mut() else {
                return;
            };
            // —— 兜底补做欠下的 `resume_rendering()` ——
            //
            // `maybe_open` 在 `open_dash` 之前调 `pause_rendering()`，唯一的配对
            // 恢复在 `open_settled`（100ms 收尾）里。三种情况会让那次恢复被跳过：
            // ① 收尾时 `try_borrow_mut` 冲突；② `arm_one_shot(OpenSettled)` 注册
            // 失败（收尾根本不执行）；③ `ReopenFrozen` 的 ResumeRender 定时器
            // 注册失败。旧代码三种都只是"跳过"——而 `poll_tick` 在 Ready/Playing
            // 下没有任何 resume，后果是**画面永久冻结**（音频继续走、画面定格）。
            //
            // Erika 没有暴露"渲染是否已暂停"的查询接口，所以用我们自己的标志做
            // 代理：只要还欠着一次 resume、且内核已不在 Opening（说明 open 早已
            // 结束、该恢复的时机到了）就在这里补做。`resume_rendering` 幂等。
            if self.pending_render_resume.get() && p.state() != PlayerState::Opening {
                p.resume_rendering();
                self.pending_render_resume.set(false);
                diag("[render] poll 补做欠下的 resume_rendering（画面冻结兜底）");
            }
            // —— open 在飞标记的兜底清理 ——
            // 内核已给出**非 Opening** 的终态（Ready/Playing/Paused/Error/Stopped）
            // 说明那次 open 已经有结果了。若 `arm_one_shot(OpenSettled)` 注册失败
            // 导致收尾从未执行，标记会一直挂着 → 之后所有重开都被守卫挡掉
            //（切画质、Error 自愈全部静默失效）。这里按内核状态兜底清位。
            if self.open_in_flight.get() && p.state() != PlayerState::Opening {
                self.open_in_flight.set(false);
            }
            // 字幕待应用（后台下载完成 → UI 线程加载外部字幕轨）
            if let Some((track_id, vtt_path)) = self.pending_subtitle.lock().unwrap().take() {
                diag(format!("[subtitle] 应用轨 #{track_id}"));
                // **先下发样式，再加载轨道**：样式路径会让 presenter 用当前
                // 已收到的字幕帧刷新 overlay；反过来（先加载后刷样式）会用
                // 尚未收到新轨帧的空 overlay 覆盖刚选中的轨道，用户看到的就是
                // "字幕闪两下就没了"。
                p.apply_subtitle_style(&self.subtitle_style);
                match p.set_subtitle_vtt(&vtt_path) {
                    Ok(id) => {
                        self.subtitle_track_id.set(Some(id));
                        diag(format!(
                            "[subtitle] Erika 轨道 id={id}，当前选中={:?}",
                            p.subtitle_track()
                        ));
                    }
                    Err(e) => diag(format!("[subtitle] 添加失败: {e}")),
                }
            }
            // 兜底：presenter 重建/换源后内核的轨道选择可能丢失，而用户侧
            // `subtitle_idx` 仍是选中态。发现不一致就把最近一次成功加载的轨
            // 重新选中（不重新下载 VTT）。
            if self.subtitle_idx.get() > 0
                && let Some(id) = self.subtitle_track_id.get()
                && p.has_subtitle_track(id)
                && p.subtitle_track() != Some(id)
            {
                p.select_subtitle_track(Some(id));
                diag(format!("[subtitle] 轮询发现轨道 #{id} 丢失，重新选中"));
            }
            // 倍速双保险：播放器端若被换源/重建意外重置回 1.0，
            // 仅在偏差时重设（set_rate 幂等，重锚时钟数学等价）。
            let want_rate = self.rate_ref.get();
            if (p.rate() - want_rate).abs() > 0.01 {
                p.set_rate(want_rate);
            }
            // 弹幕样式兜底：Erika presenter 重建（自愈）/新 open 会用默认
            // config。apply_danmaku_style 增量应用——相同配置 Unchanged
            // 零开销（不重建），仅用户样式与实际不一致时才触发 PaintOnly/
            // Layout 生效。每次轮询重设读 ref 实时值，不被调节覆盖。
            p.apply_danmaku_style(&self.danmaku_style_ref.borrow());
            // 弹幕开关双保险（与上面倍速同理）：`SetDanmakuOn` 若因
            // `RefCell` 借用冲突没写成内核，这里对齐。值一致时只剩一次
            // `danmaku_config()` 读取，零开销；不一致才下发（那是真的丢了）。
            p.sync_danmaku_enabled(self.danmaku_enabled.get());
            // 自愈：用户点过播放 + open 失败（state=Error）→ 按序换源重开。
            // open 是异步的（后台拉流），bg_open 失败（URL 404/网络）后 Erika
            // state=Error、play() 被拒（Error→Playing 非法转换）。重新 open
            // （Error→Opening 合法）→ play 在 Opening 排队 → open 完成自动播放。
            // 不盲目显示"播放中"：换源中反馈"缓冲中"，全部失败显示"未播放"。
            let wants_play = self.play_req_atomic.load(Ordering::Relaxed) > 0;
            let p_state = p.state();
            // —— 内核状态机转换打点（[perf][KERNEL]）——Erika 状态
            // 快照即内核真实状态：Opening=拉流/缓冲中、Ready=缓冲
            // 完成、Playing=播放中、Error=内核故障。仅在变化时输出
            // （本处 500ms 轮询天然去重，字段记住上一状态），用于
            // 对齐「卡顿发生时内核处于什么状态」。哨兵初值（u8::MAX）
            // 使首个采样不输出（窗口刚开/换视频重置后的首态无对比意义）。
            // 上一状态是**实例字段**：进程级 static 下两个窗口会把彼此的
            // 状态转换吞掉（A 的转换被 B 覆盖，打点缺失或串台）。
            {
                let code = perf_state_code(p_state);
                let prev = self.poll_state_code.replace(code);
                if prev != code && prev != u8::MAX {
                    event(
                        Source::Kernel,
                        "state",
                        format!(
                            "{}→{} pos={:.2}s wall={}",
                            perf_state_name(prev),
                            perf_state_name(code),
                            p.position(),
                            wall_now()
                        ),
                    );
                }
            }
            if p_state == PlayerState::Error {
                // 给刚失败的源记一次 host 失败分（会话级熔断/排序用）
                if let Some(failed) = p.opened_url().map(String::from) {
                    video::note_host_error(&failed);
                }
                // 自愈：open 失败（state=Error）→ 按序换源重开。**未点播放也换**
                // ——进入窗口的预载同样依赖可用源：若 DASH 首选失败而不换源，
                // 预载永远无效（缓存空），用户点播放只能现下现播（黑屏缓冲）。
                if self.heal_exhausted.load(Ordering::Relaxed) {
                    // 候选链已耗尽：**只跳过换源决策**，绝不能在这里 `return`。
                    //
                    // 本方法是 `poll_tick`，后半段（同一 tick 内）还要负责：显示
                    // 位置推进（`LAST_SHOWN_POS`/`shown_pos`）、拖拽松手 seek、
                    // 播放结束检测、5s 进度心跳，以及最关键的 `self.play_state = cur`
                    // ——状态只在那一处落。旧实现写成 `return`，把这一整段连带砍掉：
                    // 自愈耗尽后进度条与时间**永久停在旧值**、拖拽也不再有任何反应，
                    // 直到用户重新点播放（tick 明明还在跑，只是不再落状态）。
                    //
                    // "不重复执行换源"（含不重复 diag / 不重复重置播放状态）由
                    // 上面的 `if heal_exhausted { ... } else { ... }` 结构承担
                    // ——原先靠 `return` 达到的正是这两点。
                } else {
                    // 自愈换源：跳过"当前正在用"的源（就是刚失败的那个）。用
                    // `opened_url()` 精确比对而非死认 index 0——排序后主源未必
                    // 在 index 0，且从 0 取会重试一遍已失败的主源（实测 08h 镜像
                    // 失败后重复 open 08h，备用官方直链永远轮不到 → 播不出来）。
                    //
                    // `opened_url()` 的结果**提前到锁外**取（旧实现在
                    // `retry_sources` 持锁期间每轮循环体都查一次内核）。
                    // 比对值必须剥 `#音频` 后缀：`opened_url()` 对 DASH 返回
                    // "视频url#音频url"，候选链存纯视频 url——不剥则比对恒 false，
                    // "跳过失败源"形同虚设（实测 08h 失败后仍重复 open 08h，
                    // 备用直链永远轮不到 → 播不出来的又一根源）。
                    let current_src: Option<&str> = p
                        .opened_url()
                        .map(|cur| cur.split('#').next().unwrap_or(cur));
                    let mut next: Option<(usize, String, Option<String>)> = None;
                    {
                        let sources = self.retry_sources.lock().unwrap();
                        // —— 阶梯一：先给**刚失败的那个源**一次重开机会 ——
                        //
                        // 实测（`docs/research/bili-rs-source-paths-audit.md`）：一次
                        // 会话里 4 轮自愈、8 次开流，host 在三个镜像之间轮换，而其中
                        // 3 次 fatal 是 `avcodec Invalid data` —— **数据问题，换任何源
                        // 都一样**。PiliPlus 的恢复动作只有一个：同一个 URL 重开 +
                        // 保位置续播（`plugin/pl_player/controller.dart:964-1017` 的
                        // `stream.error` 监听 → `refreshPlayer()`；后者用
                        // `media.copyWith(start: state.position)` 保住位置），它的
                        // 前提是"失败多半是这条连接坏了，而不是这个源坏了"。
                        //
                        // 换 host 要丢缓冲、丢时钟、还要新建连接（在限速场景下可能
                        // 触发更严的限制）；而 Error 态下缓冲本来就已经没用了——重开
                        // 同一 URL 的代价近乎为零。
                        //
                        // **阶梯一：先重开刚失败的那个 URL**——不推进 `retry_index`、
                        // 不消耗候选链。只有它再失败，才落回下面的候选循环。
                        //
                        // 旧实现用"全局一次性"的 `allow_same` 开关去控制候选循环里
                        // 的"跳过已失败源"判断，语义并不是"每个源各重试一次"：它只在
                        // 第一次 Error 时为真，之后 `retry_index` 单调前进，于是
                        // sources[1]/[2] 一旦失败就被**永久跳过**（第二轮复核实测：
                        // 三候选下第 4 次 Error 直接 `get(3)=None` → 候选链提前耗尽）。
                        // 现在把"同 URL 重开"从候选循环里独立出来，循环只负责换源。
                        if !self.same_url_retried.swap(true, Ordering::Relaxed)
                            && let Some(cur) = p.opened_url().map(String::from)
                        {
                            let mut it = cur.splitn(2, '#');
                            let v = it.next().unwrap_or_default().to_string();
                            let a = it.next().map(String::from);
                            if !v.is_empty() {
                                diag("[self-heal] 阶梯1：同 URL 重开（不换源、不推进候选游标）");
                                next = Some((self.retry_index.load(Ordering::Relaxed), v, a));
                            }
                        }
                        if next.is_none() {
                            loop {
                                let idx = self.retry_index.fetch_add(1, Ordering::Relaxed);
                                let Some(cand) = sources.get(idx).cloned() else {
                                    break;
                                };
                                // 该源就是刚失败的那个（且阶梯一已用尽）→ 跳过它，
                                // 取下一个候选
                                if current_src == Some(cand.0.as_str()) {
                                    continue;
                                }
                                next = Some((idx, cand.0, cand.1));
                                break;
                            }
                        }
                    }
                    if let Some((idx, v, a)) = next {
                        // 候选链必须在**后台**备好（同 `maybe_open`）：未命中就**不推进
                        // 游标**、不提交，等后台准备完成后由 `SourcesReady` 重走本分支。
                        // 自愈路径同样挂在 UI 线程上，在这里现算测速一样会冻界面——
                        // 而且 Error 态下用户正盯着画面，冻结的观感更差。
                        let prepared = match peek_candidates(&v, a.as_deref()) {
                            Some(p) => p,
                            None => {
                                self.retry_index.store(idx, Ordering::Relaxed);
                                self.play_state.buffering = true;
                                Self::ensure_sources_prepared(
                                    cx,
                                    &self.prep_inflight,
                                    &v,
                                    a.as_deref(),
                                );
                                diag(format!(
                                    "[self-heal] 候选链后台准备中 → 本拍不换源（保留 #{idx}，等 SourcesReady）"
                                ));
                                return;
                            }
                        };
                        diag(format!(
                            "[self-heal] open 失败（state=Error），换源重试 #{idx}（{}）",
                            if wants_play { "点播" } else { "预载" }
                        ));
                        p.resume_rendering();
                        // 换源重开同样要按画质档算 read-ahead（见 `video_qn` 注释）：
                        // 换的是 host 不是画质，所以沿用当前 `video_qn` 即可。
                        let open_qn = self.video_qn.load(Ordering::Relaxed);
                        let r = match &a {
                            Some(audio) => p.open_dash_for_qn(&v, audio, open_qn, &prepared),
                            None => p.open_for_qn(&v, open_qn, &prepared),
                        };
                        if r.is_ok() {
                            // 提交成功 → 记在飞（`open_settled`/poll 兜底清位）
                            self.open_in_flight.set(true);
                            // **两级状态一起复位**：新流已经建立，之前那串失败与它
                            // 无关了。不复位的话下一次 Error 会从高位游标继续 →
                            // 候选链被提前耗尽（第二轮复核指出的问题）。
                            self.retry_index.store(0, Ordering::Relaxed);
                            self.same_url_retried.store(false, Ordering::Relaxed);
                        }
                        if r.is_err() {
                            diag(format!("[self-heal] 重试 open 提交失败: {r:?}"));
                        }
                        if wants_play {
                            // 记录换源前位置 → 换源 Ready 后由 poll seek 回续播
                            // （避免"进度归零 + 重新点播放"）。**不能立即 play()**：
                            // 此刻 Erika state 还是 Error，play() 被拒（Error→Playing
                            // 非法转换，不排队 pending_play）；等 Ready 后 poll 补发。
                            // Error 态下 p.position() 已被 Erika 清零，必须用
                            // 最近有效位置（last_good_pos_ms）作为续播回退点，
                            // 否则换源后从 0 重播（"重新播放/进度归零"根因之一）。
                            let cur = self.last_good_pos_ms.load(Ordering::Relaxed) as f64 / 1000.0;
                            if cur > 1.0 {
                                self.heal_resume_pos_ms
                                    .store((cur * 1000.0) as u64, Ordering::Relaxed);
                            } else {
                                self.heal_resume_pos_ms.store(0, Ordering::Relaxed);
                            }
                            // 新的一条流：上一轮那条流的 seek 记账作废（见
                            // `resume_seek_sent`）
                            self.resume_seek_sent.set(false);
                            self.resume_after_heal.store(true, Ordering::Relaxed);
                            // 只改这两个字段（同 open_settled 的说明）：整份重建会
                            // 让音量/倍速/弹幕开关/时长在换源瞬间跳回默认。
                            //
                            // **不要把 `is_playing` 置 false**：那是"用户按了暂停"
                            // 的视觉语义——自动换源因此看起来像"播放中自己暂停了"
                            //（用户 2026-09-14 反馈："甚至自己就自动暂停了"）。
                            // 用户的播放意图没有改变，这里只是暂时没有画面，用
                            // `buffering` 如实表达即可（控制条显示转圈）。
                            self.play_state.buffering = true; // 换源重试中，反馈"缓冲中"而非黑屏
                        } else {
                            // 预载：换源后等 Ready 补发 preload。重新 open 会清
                            // Erika 的 pending_preload（bg_open_ok 置 None），
                            // 不能依赖排队自动执行 → 置标记由下方分支补发。
                            self.preload_pending.store(true, Ordering::Relaxed);
                            self.play_state.is_playing = false;
                            self.play_state.buffering = false;
                        }
                    } else {
                        self.heal_exhausted.store(true, Ordering::Relaxed);
                        diag("[self-heal] 所有候选源均已失败，停止重试（点播放可重开）");
                        self.preload_pending.store(false, Ordering::Relaxed);
                        self.resume_after_heal.store(false, Ordering::Relaxed);
                        self.heal_resume_pos_ms.store(0, Ordering::Relaxed);
                        // 保留其余字段（position/duration/rate 等）——Default
                        // 重建会让进度/时长归零闪烁（此前鬼畜的另一半根源）
                        self.play_state.is_playing = false;
                        self.play_state.buffering = false;
                    }
                }
            } else if self.preload_pending.load(Ordering::Relaxed)
                && !wants_play
                && p_state == PlayerState::Ready
                && !p.is_playing()
            {
                // self-heal 换源后 Ready → 补发 preload（下载第一段缓存，
                // 点播放命中缓存秒开；若 preload 中被用户 play 取消则由
                // Erika 处理，源缓存保留、demux 复位到 0 继续秒开）。
                self.preload_pending.store(false, Ordering::Relaxed);
                p.preload(Duration::from_secs(60));
                diag("[self-heal] 换源后 Ready → 补发 preload");
            } else if !wants_play
                && p_state == PlayerState::Ready
                && !p.is_playing()
                && !self.heal_exhausted.load(Ordering::Relaxed)
            {
                // —— 预载期停滞自愈（2026-09-02）——
                // 用户进入播放页但未点播放：内核 Ready、预载/整片预载桶
                // 在后台下数据。实测出现过「在飞段 4/4 挂死 + 网络
                // 0KB/s 持续 30s+」（CDN 单 IP 并发限流惩罚连接），此时
                // 点播放只能黑屏转圈等 join 超时——而饥饿换源只在
                // playing 时生效，预载期无人监管。此分支：字节停涨
                // ≥12s 且仍有在飞段（连接挂死而非下载完成/未开始）
                // → 与 Error 自愈共用候选链换源，换完由上面的
                // preload_pending 分支补发 preload。
                let ndp = p.network_diag();
                let total_dl = ndp.video.downloaded_bytes + ndp.audio.downloaded_bytes;
                // 单调时钟：此段写 source_opened_at_ms（与策略段共用、
                // 供 since_open_sec 读），必须走 policy_now_ms 保持一致
                let now_ms = policy_now_ms();
                if self.last_preload_dl.replace(total_dl) != total_dl {
                    self.last_preload_growth_ms.set(now_ms);
                }
                // 停滞基准取「上次增长」与「本源 open」较新者：换源后
                // downloaded_bytes 从 0 重计，沿用旧基准会把新源起速期
                // 误判成停滞（与饥饿换源同款处理）。
                let growth_base = self
                    .last_preload_growth_ms
                    .get()
                    .max(self.source_opened_at_ms.load(Ordering::Relaxed));
                let stalled_ms = now_ms.saturating_sub(growth_base);
                let in_flight = ndp.video.prefetch_in_flight + ndp.audio.prefetch_in_flight;
                // `diag_trusted()`：多窗口/直播并存时 Erika 的进程级诊断槽是
                // **别人的数字**，这里的 in_flight / downloaded_bytes 同样来自
                // 那些槽——据此换源会给健康 host 记失败分（同策略段的保守降级）。
                let stalled =
                    diag_trusted() && stalled_ms >= 12_000 && in_flight > 0;
                // 冷却 15s：新源 open + 桶起速需要数秒，连续换只会
                // 换源风暴（与饥饿换源 20s 冷却同义，预载期无播放
                // 压力可稍短）。
                let cooldown_ok = now_ms.saturating_sub(self.last_preload_switch_ms.get()) >= 15_000;
                if stalled && cooldown_ok {
                    if let Some(failed) = p.opened_url().map(String::from) {
                        video::note_host_error(&failed);
                    }
                    // 跳过当前源取下一候选（与 Error 自愈共用 retry_index
                    // 游标；比对剥 `#音频` 后缀，见 Error 分支注释）
                    let current = p
                        .opened_url()
                        .map(|s| s.split('#').next().unwrap_or(s).to_string());
                    let mut next: Option<(usize, String, Option<String>)> = None;
                    {
                        let sources = self.retry_sources.lock().unwrap();
                        for _ in 0..sources.len() {
                            let idx = self.retry_index.fetch_add(1, Ordering::Relaxed);
                            let Some(cand) = sources.get(idx).cloned() else {
                                break;
                            };
                            if current.as_deref() == Some(cand.0.as_str()) {
                                continue;
                            }
                            next = Some((idx, cand.0, cand.1));
                            break;
                        }
                    }
                    if let Some((idx, v, a)) = next {
                        // 候选链必须在**后台**备好（同 `maybe_open` / 上一处换源）：
                        // 未命中就不推进游标、不提交，等 `SourcesReady` 重走本分支。
                        let prepared = match peek_candidates(&v, a.as_deref()) {
                            Some(p) => p,
                            None => {
                                self.retry_index.store(idx, Ordering::Relaxed);
                                Self::ensure_sources_prepared(
                                    cx,
                                    &self.prep_inflight,
                                    &v,
                                    a.as_deref(),
                                );
                                diag(format!(
                                    "[preload-heal] 候选链后台准备中 → 本拍不换源（保留 #{idx}，等 SourcesReady）"
                                ));
                                return;
                            }
                        };
                        diag(format!(
                            "[preload-heal] 预载停滞 {}s（在飞 v{}+a{}，0 字节增长）→ 换源",
                            stalled_ms / 1000,
                            ndp.video.prefetch_in_flight,
                            ndp.audio.prefetch_in_flight,
                        ));
                        p.resume_rendering();
                        // 见上一处换源重开：画质档不变，沿用 `video_qn`。
                        let open_qn = self.video_qn.load(Ordering::Relaxed);
                        let r = match &a {
                            Some(audio) => p.open_dash_for_qn(&v, audio, open_qn, &prepared),
                            None => p.open_for_qn(&v, open_qn, &prepared),
                        };
                        if r.is_ok() {
                            self.open_in_flight.set(true);
                            self.last_preload_switch_ms.set(now_ms);
                            self.source_opened_at_ms.store(now_ms, Ordering::Relaxed);
                            self.last_preload_growth_ms.set(now_ms);
                            // 换源后 Ready → 由 preload_pending 分支补发 preload
                            self.preload_pending.store(true, Ordering::Relaxed);
                        }
                    } else {
                        self.heal_exhausted.store(true, Ordering::Relaxed);
                        diag(
                            "[preload-heal] 候选链已尽，停止预载期换源（点播放由 open-effect 兜底重开）",
                        );
                    }
                }
            } else if self.resume_after_heal.load(Ordering::Relaxed)
                && wants_play
                && p_state == PlayerState::Ready
            {
                // 换源/起播续播：新源 Ready → seek 回目标位 + play。
                // 实现收拢在 [`Self::resume_when_ready`]（与 50ms 就绪探测链
                // **共用同一段代码**：探测链负责"内核就绪的那一拍"，
                // 这里是兜底——探测链注册失败/被借用冲突挡掉时照样能续播）。
                //
                // 旧实现把这段内联在这里，于是续播的机会**只存在于 500ms 采样
                // 点**：内核 Ready 之后平均白等 250ms、最坏 500ms 才交出 seek，
                // 而 seek 之前那段"等回填字节"才是起播延迟的大头（实测 4.98s /
                // 5.10s）——越早交出，越早开始等。
                Self::resume_when_ready(
                    p,
                    &self.start_gate_deadline_ms,
                    &self.detail,
                    &self.heal_resume_pos_ms,
                    &self.resume_after_heal,
                    &self.resume_seek_sent,
                    &mut self.play_state,
                    self.surface_attached,
                );
            }
            let pos = p.position();
            let playing = p.is_playing();
            // ⚠️ **必须过稳定判据**，不能直接用内核值。实测同一个视频的时长会在
            // 几百毫秒里从 232.7s 跳到 2015.6s（起播瞬间报的是错的），直接把错值
            // 当常量渲染出去 = 用户看到"进度条一进来就满"+"左右时间对不上"。
            // 完整事故记录见 `clamp_duration` 的文档。
            let dur = self.clamp_duration(p.duration().unwrap_or(0.0));
            // 位置也钳到时长内：换源瞬间 position 可能还是旧源的（时长小），
            // 于是 `position > duration` → 滑块被顶到最右、左右时间自相矛盾。
            // 实测事故：`pos=816s / dur=219s`（372%）。
            let pos = if dur > 0.0 { pos.clamp(0.0, dur) } else { pos.max(0.0) };
            // 记录最近有效位置：播放中且位置>0.5s 才记（避免 0/起播抖动
            // 污染）。self-heal（Error 态 position()=0）换源续播时取此值。
            if playing && pos > 0.5 {
                self.last_good_pos_ms
                    .store((pos * 1000.0) as u64, Ordering::Relaxed);
            }
            // 新播放 run 起点（上一 tick 非播放 → 本 tick 播放）→ 记录
            // 源打开时刻：它是缓冲爬坡宽限（policy RAMP_GRACE_SEC）与
            // 双流停滞基准（growth_base）的起点。换画质/重开经 Opening
            // 回到播放时同样触发，起速宽限自动重置。
            //
            // 边沿标志是**实例字段**（字段注释里有完整因果）：进程级 static
            // 下两个播放窗口同时播放时，第二个窗口的 `swap` 恒返回 true →
            // 它永不写 `source_opened_at_ms` → `since_open_sec` 恒 0 →
            // 自动策略（换 host / 升降档 / 慢网提示）对它永久失效。
            if playing && !self.prev_playing.replace(true) {
                // 单调时钟：source_opened_at_ms 同时被策略段 since_open_sec
                // 读取，必须与策略段同基准
                self.source_opened_at_ms
                    .store(policy_now_ms(), Ordering::Relaxed);
            }
            // —— 续播纠偏：heal/降档重开期间用户又点了播放 → Erika 的
            // pending_play 在 Ready 后从 0 自动开播，抢在续播 seek 之前
            //（实测"播两三秒跳回从零"鬼打墙）。在播但明显低于续播目标位 →
            // 立即 seek 纠偏；到达/超过目标位 → 续播完成清标记。
            //
            // 实现收拢在 [`Self::resume_correct_if_playing`]（与 50ms 就绪探测链
            // 共用）；**主路径已经不该走到这里**——`play_dispatch` 从源头上不
            // 允许在 `Opening` 期间排 `pending_play`，所以"内核自行从 0 开播"
            // 只在下面的残存场合出现：用户手动 play / 弹幕输入框关闭后恢复播放。
            // 留着它是**兜底**，不是主流程。
            if self.resume_after_heal.load(Ordering::Relaxed) && playing {
                Self::resume_correct_if_playing(
                    p,
                    &self.heal_resume_pos_ms,
                    &self.resume_after_heal,
                    &self.start_gate_deadline_ms,
                    &self.resume_seek_sent,
                );
            }
            // ===== 空降助手：片段跳过（赞助/推广/过场等）=====
            // 每 tick 检查当前位置是否落在片段内，按类别动作处理：
            // 总是跳过 → 直接 seek 到片段尾；跳过一次 → 本视频只跳一次；
            // 手动跳过 → 置激活片段（控制栏上方显示"跳过片段"按钮）；
            // 禁用 → 忽略。跳过时 Toast 提示 + 按设置上报统计。
            if enabled() && pos > 0.5 {
                // 持锁借用而非克隆：本 tick 每 500ms 跑一次，旧实现把整个
                // 片段 Vec（含 uuid/category 等 String）复制一遍只为只读
                // 扫描。注意锁顺序固定 settings → segs → skipped_once，
                // 无反向路径（下面"执行跳过"要 insert 前必须放下前面两把锁）。
                let segs_guard = self.sb_segments.lock().unwrap();
                // `skipped_once` 只读快照**取一次**：旧实现在循环体内逐段加解锁
                // （片段多时每 tick 数十次）。
                let skipped_once = self.sb_skipped_once.lock().unwrap();
                let mut manual_now: Option<(String, f64, f64, String)> = None;
                let mut skip_to: Option<(f64, String, String)> = None; // (目标秒, 类别, uuid)
                // 设置也**只读借用**（`with_settings`）而不是 `snapshot()`：
                // 后者每 tick 把整个 Settings 克隆一遍（`HashMap<String,
                // SegmentAction>` + `user_id` String ≈ 10 次堆分配/tick），
                // 而这里只需只读扫描——闭包内零分配。
                // 闭包内**不得**调用 sponsorblock 的加锁 API（`snapshot` /
                // `save` / `load`）：本闭包正持 settings 锁，同锁重入会死锁。
                let (show_toast, track_stats) = with_settings(|s| {
                    for seg in segs_guard.iter() {
                        if seg.action_type != "skip" {
                            continue; // mute/full/poi/chapter 暂不处理
                        }
                        let (start, end) = (seg.segment[0], seg.segment[1]);
                        if end - start < s.min_duration {
                            continue;
                        }
                        let action = action_of(s, &seg.category);
                        let in_segment = pos >= start && pos < end;
                        match action {
                            SegmentAction::Disabled => {}
                            SegmentAction::AlwaysSkip
                            | SegmentAction::SkipOnce => {
                                let already = action
                                    == SegmentAction::SkipOnce
                                    && skipped_once.contains(&seg.uuid);
                                if in_segment && !already {
                                    skip_to = Some((end, seg.category.clone(), seg.uuid.clone()));
                                    break;
                                }
                            }
                            SegmentAction::ManualButton => {
                                if in_segment {
                                    manual_now = Some((
                                        seg.uuid.clone(),
                                        start,
                                        end,
                                        // category_label 返回 &'static str，
                                        // 原实现 .to_string() 又分配一次
                                        category_label(&seg.category)
                                            .to_owned(),
                                    ));
                                    break;
                                }
                            }
                        }
                    }
                    (s.show_toast, s.track_stats)
                });
                // 只读快照用完即放（下面的"执行跳过"要 insert 回同一个锁，
                // 同线程二次加锁会死锁）
                drop(skipped_once);
                drop(segs_guard);
                // 手动跳过按钮状态（渲染层 ≤500ms 延迟显示）
                {
                    let mut m = self.sb_manual.lock().unwrap();
                    if *m != manual_now {
                        *m = manual_now;
                    }
                }
                // 执行跳过（每 tick 最多一个）
                if let Some((target, category, uuid)) = skip_to {
                    p.seek(target);
                    // 只在这里为去重集合复制一份 uuid，后续上报/日志直接
                    // 用所有权转移（此前两次调用都各自克隆）
                    self.sb_skipped_once.lock().unwrap().insert(uuid.clone());
                    if show_toast {
                        // Toast 经消息落状态（`SetSbToast`）：本方法持有 player 的
                        // `RefMut`，不能直接改 self 字段之外的借用路径，且消息化
                        // 与 UI 回调的写法统一。
                        let _ = cx.sender().send(PlayerMsg::SetSbToast(Some((
                            format!(
                                "已跳过 {}（{:.0}秒）",
                                category_label(&category),
                                target - pos
                            ),
                            Instant::now(),
                        ))));
                    }
                    if track_stats {
                        report_viewed(&uuid);
                    }
                    diag(format!("[sb] 跳过 {category} 片段 → {target:.1}s"));
                }
            }
            // 观看进度上报（B 站历史记录云同步根因）：播放中每 15s 向
            // x/v2/history/report 上报一次当前位置。不报 → 账号云历史里
            // 没有本客户端看过的视频 → 我的页历史记录永远是空的。
            // 未登录/失败静默（report_watch_progress 内部处理）。
            if playing && pos > 1.0 {
                // 节流锚点是**实例字段**：进程级 static 下同时开两个播放窗口时
                // 15s 内只有一个能上报 → 另一个视频在 B 站云历史里的进度缺失。
                let rep_now = now_ms();
                if rep_now.saturating_sub(self.last_report_at.get()) >= 15_000 {
                    self.last_report_at.set(rep_now);
                    let meta = self.detail.lock().unwrap().as_ref().map(|d| (d.aid, d.cid));
                    if let Some((aid, cid)) = meta {
                        report_watch_progress(aid, cid, pos.max(0.0) as u64);
                    }
                }
            }
            // 卡住诊断：playing 只反映 is_playing（state==Playing）。卡住时
            // pos 冻结但 state 可能仍是 Playing（worker 阻塞）或已变
            // Paused/Seeking——打完整 state 区分两种"卡住"。
            //
            // **必须节流到 5s**：本方法每 500ms 跑一次，无条件 `format!` + 投递
            // 日志通道会在 UI 线程产生持续分配——这正是同一方法下方（policy 心跳
            // 段）把另一处降到 5s 的理由，此处旧代码自相矛盾地留着每 tick 打一条。
            // 有真实状态变化（`last_poll_state_code` 变）才额外立即打印，保证
            // "卡住发生在哪一刻"仍然可查。
            {
                let code = perf_state_code(p.state());
                let changed = self.last_poll_state_code.get() != code;
                let due = policy_now_ms().saturating_sub(self.last_poll_log_at.get()) >= 5_000;
                if changed || due {
                    self.last_poll_log_at.set(policy_now_ms());
                    self.last_poll_state_code.set(code);
                    diag(format!(
                        "[poll] pos={pos:.2} dur={dur:.2} playing={playing} state={}",
                        perf_state_name(code)
                    ));
                }
            }
            // 首次进入播放态 → 标记"已播放过"（暂停时 overlay 保留最后一帧、
            // 不再回封面）。ever_ref 防重复置位（只触发一次重渲染）。
            if playing && !self.ever_played_ref.load(Ordering::Relaxed) {
                self.ever_played_ref.store(true, Ordering::Relaxed);
                self.ever_played = true;
            }
            // 播放结束：进度到末尾且停止
            // 去重标志是**实例字段**（进程级 static 下第二个窗口的"结束"会被
            // 第一个窗口的置位吞掉，不弹结束横幅）。
            if !playing && dur > 0.0 && pos >= dur - 0.8 && pos > 1.0 {
                if !self.ended_marked.replace(true) {
                    self.ended = true;
                }
            } else if playing {
                self.ended_marked.set(false);
            }
            // 进度条拖拽检测：LAST_VALUE_AT 只在**用户真实拖拽**时刷新（程序
            // 刷新的 ValueChanged 已按时间戳过滤）。用户拖拽中每次值变化
            // 刷新 → age <1200 → 显示值保持拖拽值。松手后无新值变化 → age 增长
            // → 判定"拖拽停止"，若目标偏离播放位置 > 0.8s 才 seek（避免偶发
            // 误判触发 seek 风暴）。
            // 策略全程用单调时钟：所有策略锚点的间隔测量都靠它，
            // 墙钟跳变会被放大成误判（见 policy_now_ms 注释）。
            let now_ms = policy_now_ms();
            // —— 过渡提示的兜底淡出（与网络状态无关）——
            // `switch_notice` 是渲染期的悬浮提示（黑底、`is_hit_test_visible(false)`
            // 不吃点击、**没有任何自带计时**，只有显式置 None 才消失）。详见字段
            // 注释：弱网下"供给已恢复"可能长时间不成立，提示会永久挂屏——用户
            // 2026-09-14 反馈的"提示一小段文字然后在那里卡住不动"。
            // 这里给它一个 6 秒硬上限，与网络状态解耦。
            {
                const NOTICE_AUTO_DISMISS_MS: u64 = 6_000;
                let at = self.notice_set_at_ms.load(Ordering::Relaxed);
                if self.switch_notice.is_none() {
                    // 已被别处清掉 → 复位计时，下一条提示重新开始计
                    self.notice_set_at_ms.store(0, Ordering::Relaxed);
                } else if at == 0 {
                    // 新出现的提示 → 打时间戳
                    self.notice_set_at_ms.store(now_ms, Ordering::Relaxed);
                } else if now_ms.saturating_sub(at) >= NOTICE_AUTO_DISMISS_MS {
                    self.switch_notice = None;
                    self.notice_set_at_ms.store(0, Ordering::Relaxed);
                    diag("[notice] 过渡提示 6s 未自行清除 → 兜底淡出");
                }
            }
            // —— 网络变化检测（用户要求）—— 每 30s 读一次 WiFi SSID：
            // 网络名变化 = 网络环境切换 → 打日志 + 重置 ABR 冷却/计数，
            // 让画质按新网络的实测带宽立即重新评估（est_bps 由 Erika
            // 源实时估算，2s 内跟上新网络；重置冷却让升/降档不用等）。
            {
                static LAST_SSID_CHECK_AT: AtomicU64 = AtomicU64::new(0);
                static LAST_SSID: Mutex<Option<String>> = Mutex::new(None);
                if now_ms.saturating_sub(LAST_SSID_CHECK_AT.load(Ordering::Relaxed)) >= 30_000 {
                    LAST_SSID_CHECK_AT.store(now_ms, Ordering::Relaxed);
                    if let Some(ssid) = current_ssid() {
                        let mut last = LAST_SSID.lock().unwrap();
                        if last.as_deref() != Some(ssid.as_str()) {
                            diag(format!(
                                "[net] 网络切换: {:?} -> {ssid}（重置 ABR 冷却，重新评估画质）",
                                *last
                            ));
                            *last = Some(ssid);
                            self.abr_last_downshift_ms.store(0, Ordering::Relaxed);
                        }
                    }
                }
            }
            // 网络诊断节流 2s（每 500ms poll 打会刷屏）。卡住时若
            // speed≈0 且 cache 窗口不再增长 → source 供给饿死（网络卡死/
            // 连接挂起）；若 speed 正常但 pos 冻结 → 解码/渲染/时钟问题。
            //
            // ⚠️ **2026-10-24 性能专项：三条合成一条**。此前这里是连续
            // `diag(format!(..))` × 3（[net] 流 + [net] 升档判据 + [slot] 槽快照），
            // 各自一次 `String` 分配 + 一次 channel 投递 + 写线程一次 write/flush。
            // 它们的采样周期、用途、读者完全相同（都是给人眼看的一拍快照），
            // 拆成三条只是历史堆积。合并后：分配 3→1、投递 3→1、稳态行数降 2/3，
            // 信息量一条不少（用 ` | ` 分段）。
            static LAST_NET_DIAG_AT: AtomicU64 = AtomicU64::new(0);
            if now_ms.saturating_sub(LAST_NET_DIAG_AT.load(Ordering::Relaxed)) > 2_000 {
                LAST_NET_DIAG_AT.store(now_ms, Ordering::Relaxed);
                let nd = p.network_diag();
                let v = &nd.video;
                let a = &nd.audio;
                // 升档判据吞吐（**估算值**，由 `policy::link_estimate_label`
                // 统一标 `≈` + "估算"）：窗口未满时采样实测供给学出，窗口满时供
                // `policy::effective_supply_bps` 判升档用。这里显示的是**上一拍**
                // 的估计（本 tick 的观测在下面的策略段才喂进去），诊断够用。
                let tp_diag = self.link_tp.get();
                // 槽原始快照（诊断"缓存 0%"：区分 槽未 publish / 被 drop 清空）
                let sv = source_diag_snapshot_slot(0);
                let sa = source_diag_snapshot_slot(1);
                diag(format!(
                    "[net] V: speed={:.0}KB/s cache={:.1}/{:.1}MB pref={} dl={}B{} | A: speed={:.0}KB/s cache={:.1}/{:.1}MB pref={} dl={}B{} \
                     | 吞吐 {} 采样{} 证伪{} | slot V: cl={:?} cs={} ce={} | A: cl={:?} cs={} ce={}",
                    v.download_speed_bps / 1024.0,
                    v.cache_end.saturating_sub(v.cache_start) as f64 / 1_048_576.0,
                    v.content_length.unwrap_or(0) as f64 / 1_048_576.0,
                    v.prefetch_in_flight,
                    v.downloaded_bytes,
                    // **不许把"不需要下载"显示成"没有速度"**：整片下完后
                    // `speed=0` 是预期，不是故障（真机事故现场）。
                    if v.whole_file_cached {
                        "（已完整缓冲：无字节到达属预期）"
                    } else {
                        ""
                    },
                    a.download_speed_bps / 1024.0,
                    a.cache_end.saturating_sub(a.cache_start) as f64 / 1_048_576.0,
                    a.content_length.unwrap_or(0) as f64 / 1_048_576.0,
                    a.prefetch_in_flight,
                    a.downloaded_bytes,
                    if a.whole_file_cached { "（已完整缓冲）" } else { "" },
                    policy::link_estimate_label(tp_diag.estimate_bps()),
                    tp_diag.samples(),
                    tp_diag.penalized(),
                    sv.content_length,
                    sv.cache_start,
                    sv.cache_end,
                    sa.content_length,
                    sa.cache_start,
                    sa.cache_end,
                ));
            }
            // ===================== 播放源策略中枢（单一决策器） =====================
            // 2026-09-02 无感化改造（design_playback_source_rework.md）：原先
            // ABR / starve / stall 三路交织在本 poll 里——三套阈值互不统辖、
            // 缓冲口径用字节（同一阈值在不同画质下对应 2s~40s 余量）、同 tick
            // 需防双开标志位。现收敛为 `player::policy::decide`（纯函数，可
            // 表驱动单测）：输入观测快照，输出唯一动作，本 tick 最多执行一个。
            //
            // 职责重划：**内核负责"换 host"**（Erika K1~K4 已做到零缓存丢失
            // 的无感切换，宿主用双流对照判据确认有收益后经
            // `request_host_switch` 触发）；**客户端只在真失败时整流重开**
            // （Error 走上方 self-heal；位置冻结 20s 且供给≈0 走 ReopenFrozen）
            // ——重开会丢弃全部缓冲、时钟归零，单次可见停顿 20s 量级，「慢」
            // 只降档：降档减少需求让缓冲回填，比重开便宜两个数量级。
            let nd2 = p.network_diag();
            // 供给 = 视频+音频源内 est_bps（2s EMA，字节/秒）×8 转 bps。
            // **绝不用宿主字节差分**（`download_speed_bps`；粒度是宿主 1s 的
            // FPS 采样周期）：差分在预取段传输期间不动，会把"正在缓慢下载"
            // 误判成"无供给"（历史事故：无故换源 / 连环降档的根因）。差分仅
            // 保留给诊断浮窗观感。
            let supply_bps = (nd2.video.est_bps + nd2.audio.est_bps) * 8.0;
            let auto_on = self.auto_qn.get();
            // **只取策略需要的 3 个字段，不要 clone 整模型**：
            // `VideoDetailModel` 含 `related`（20~40 项，每项多个 String）、
            // `pages`、`desc` 等大字段，整模型 clone 每 500ms 会在 UI 线程
            // 产生上百次堆分配、数百 KB 垃圾。
            //
            // 注意：下面 `d.qualities.clone()` **确实还在 clone 档位表**
            // （`Vec<(u64, String)>`，5~8 项、每项一个短 String ≈ 固定几次
            // 小分配/tick）。这与"绝不 clone"的字面承诺不完全一致，是**已知
            // 且暂时接受**的：`qualities` 定义在 `model::VideoDetailModel`
            // （`src/model/mod.rs`，不在本次改动范围内），改成共享
            // `Arc<[(u64, String)]>` 会牵连详情写回路径、序列化与画质菜单；
            // 而它是常数级小表，代价远低于整模型 clone。要优化请先动 model 层。
            //
            // 用**块作用域**把 guard 生命周期限制在此处：既不克隆整模型，又不
            // 会把锁延长到 tick 末尾（同 tick 后续 detail.lock() 会非递归
            // 锁重入自死锁，2026-09-01 AppHang 事故）。块内不调用任何
            // detail.lock()，安全。
            let (current_qn, max_qn, qualities) = {
                let guard = self.detail.lock().unwrap();
                match guard.as_ref() {
                    Some(d) => (d.current_qn, d.max_available_qn, d.qualities.clone()),
                    None => (80, 80, Vec::new()),
                }
            };
            // —— 当前档位的视频需求：**实测码率优先** ——
            //
            // `content_length × 8 / duration` 是这条视频流的真实平均码率。
            // 估算表把 1080P 记成 3.0Mbps、而 B 站 1080P 实际常在 4~6Mbps，
            // 偏低的需求会让 `ratio = supply/demand` 与 `buffer_sec` **一起
            // 虚高**，于是 `policy::is_starving` 的两个条件（ratio<0.6 且缓冲
            // <2s）同时失效 —— 真饿着的流被判 `Hold`，缓冲在低位反复抖动，
            // 这正是用户反馈的"一卡一顿"。
            //
            // `duration` 取 `play_state`（上一拍写入）而不是再借一次 player：
            // 它是视频时长常量，晚一拍无影响，也避免与下面的 `nd2` 采集路径
            // 争 `RefCell` 借用。两个量齐备才用实测，否则回落估算表。
            let play_dur = self.play_state.duration;
            let base_demand = policy::qn_demand_bps(current_qn);
            let measured_video_bps = nd2
                .video
                .content_length
                .zip(if play_dur > 1.0 { Some(play_dur) } else { None })
                .map(|(len, d)| len as f64 * 8.0 / d)
                .filter(|v| v.is_finite() && *v > 0.0)
                // **区间钳制**：`duration` 由内核 `p.duration()` 提供、只在
                // "位置或播放态变化"时刷新，分P/换视频后若位置短暂冻结，可能拿
                // **上一个 P 的时长**去配新的 `content_length`，算出离谱的码率。
                // 钳到估算表的 0.5×~4× 以内（B 站各档真实码率与表值的偏差不会
                // 超出这个范围），超界就判为输入不可信 → 回落估算表。
                .filter(|v| *v >= base_demand * 0.5 && *v <= base_demand * 4.0);
            let demand_bps = measured_video_bps
                .unwrap_or_else(|| policy::qn_demand_bps(current_qn))
                + policy::AUDIO_DEMAND_BPS;
            // —— 前向预读窗口余量（"窗口已满"判定的输入，2026-09-03 顺序长读）——
            //
            // 内核把"每 256KB 一个 Range 请求"换成"一条持续的顺序长流 + 环形缓冲
            // + 背压"之后，**窗口一满读线程就不读 socket**（`StreamBuffer::has_space`
            // → `sequential_reader_loop` 的背压本体），`est_bps` 的差分随之被钳到
            // demux 消费速率 ≈ 当前档位需求 —— "链路还有多少余量"从此不再出现在
            // 任何诊断字段里。于是只靠 `supply ≥ 1.3×demand` 判充裕会把"网络完全
            // 够用"判成不健康（升档永久不触发）。补法是"窗口满"这条正面证据，
            // 完整因果见 `policy::is_read_ahead_saturated` / `is_healthy`。
            //
            // 口径 = `demux_cache_end（长流窗口终点，绝对字节）− 播放位置换算字节`。
            // **必须用 demux 窗**：`max_video_cache_end` 掺了整片预载桶
            // （`cache_end = max(demux_end, 桶 covered_until)`）又是只增不减的单调
            // 前沿，seek 之后会指到旧位置 → 把"窗口满"判成真、误放行升档。
            //
            // 位置→字节用 `pos / duration × 视频总长`（与上面 `measured_video_bps`
            // 同一套换算；VBR 下有偏差，判据侧留了 10% 余量吸收）。时长未知
            // （分P 切换空档 / 未开流）→ `None`，该信号不参与判定，不会误判成"满"。
            //
            // **换算结果再夹进真实窗口 `[cache_start, demux_cache_end]`**：分P
            // 切换的短暂空档里 `play_state.duration` 可能还是**上一个 P** 的时长，
            // 换算出的 `pos_bytes` 会小于窗口起点——那样 `demux_cache_end −
            // pos_bytes` 会**大于整个已缓冲窗口**，把"只缓存了几 MB"算成"窗口已满"。
            // 夹取后该量恒 ≤ 窗口字节数：宁可少判满（漏升档），不能多判满。
            let video_ahead_bytes = nd2
                .video
                .content_length
                .zip(if play_dur > 1.0 { Some(play_dur) } else { None })
                .map(|(len, d)| {
                    // ⚠️ 窗口尚未建立时 `cache_start > demux_cache_end`（seek / 换源 /
                    // 分P 切换的那一瞬间实测出现过 `cache_start = 8390839`、
                    // `demux_cache_end = 0`）：此时下面的夹取会因为 `min > max` 让
                    // `f64::clamp` **直接 panic**，而 panic 发生在 UI 线程的组件消息
                    // 处理里 → 穿过 reactor 的 `extern "system"` 回调 →
                    // `panic_cannot_unwind` → 整个进程 abort（2026-10-16 实测崩溃）。
                    // 窗口无效时该信号本身没有意义，按 0 处理（判据侧只把它当"窗口未满"）。
                    let (win_start, win_end) = (nd2.video.cache_start, nd2.video.demux_cache_end);
                    if win_end < win_start {
                        return 0.0;
                    }
                    let pos_bytes = ((pos / d).clamp(0.0, 1.0) * len as f64)
                        .clamp(win_start as f64, win_end as f64);
                    (win_end as f64 - pos_bytes).max(0.0)
                })
                .filter(|v| v.is_finite())
                .map(|v| v as u64);
            // —— 双流各自的字节增长基准（拆自原合并口径）——
            // 停滞基准取「上次增长时刻」与「本源 open 时刻」的较新者：换
            // host / 重开后字节从 0 重新累计，沿用旧基准会把起速期误判成
            // 停滞（换源风暴的根因之一）。双流分开看是**双流对照判据**的
            // 基础：视频停而音频在涨 = 单 host 问题（换 host 有收益）；
            // 双流皆停 = 整体断网（换了也没用）。
            // 双流字节基线与动作锚点全部是**实例字段**（字段注释里有完整因果：
            // 进程级 static 会让两个窗口的 poll 在同一 UI 线程上互相覆盖基线，
            // `downloaded_bytes > pv` 退化成跨窗口比较 → 真死流检不出来 /
            // 算出巨值误换 host；冷却锚点共用则一个窗口换源会重置另一个窗口
            // 的冷却）。
            if playing {
                let pv = self.last_video_dl.replace(nd2.video.downloaded_bytes);
                let pa = self.last_audio_dl.replace(nd2.audio.downloaded_bytes);
                if pv == u64::MAX || nd2.video.downloaded_bytes > pv {
                    self.last_video_growth_ms.set(now_ms);
                }
                if pa == u64::MAX || nd2.audio.downloaded_bytes > pa {
                    self.last_audio_growth_ms.set(now_ms);
                }
            }
            let opened_ms = self.source_opened_at_ms.load(Ordering::Relaxed);
            // 自适应供给事实（值 + 它针对的 host，成对取出）：单次快照调用，
            // 保证"值属于谁"与"host 写着谁"不可能对不上。
            let adaptive_supply = supply_snapshot();
            let video_growth_base = self.last_video_growth_ms.get().max(opened_ms);
            let audio_growth_base = self.last_audio_growth_ms.get().max(opened_ms);
            let mut snap = policy::Snapshot {
                playing,
                seek_locked: false,
                // 多窗口 / 直播并存时，Erika 的**进程级** 2 槽诊断里是别的流的
                // 数字：策略必须停止采信（否则无收益换 host、错误升降档、误报
                // 「网络较慢」）。单窗口时恒为 true，行为不变。
                diag_trusted: diag_trusted(),
                auto_quality: auto_on,
                notice_active: self.net_notice_active.load(Ordering::Relaxed),
                // 源未打开过（opened_ms==0）→ 视为仍在起速宽限内
                since_open_sec: if opened_ms == 0 {
                    0.0
                } else {
                    now_ms.saturating_sub(opened_ms) as f64 / 1000.0
                },
                // **只认视频槽的候选数**：SwitchHost 动作最终只请求
                // `request_host_switch(0)`（视频槽）。若用 max(视频,音频)，
                // 当视频仅 1 个候选、音频有 3 个时会误判"有得换"——
                // 内核对单候选源直接 return，于是每 10s 空转一次并给
                // 唯一的（可能健康的）host 记失败分，污染下次开播排序。
                candidate_count: nd2.video.candidate_count,
                supply_bps,
                // 链路吞吐估计由下面的观测块在本 tick 回填（`LinkThroughput`）。
                link_estimate_bps: None,
                // **自适应层的线路能力估计**（统一供给事实的第三源）：选路层的
                // 独立探测结果。⚠️ 它与 `adaptive_host` **成对**填：值必须是那份
                // 探测针对的那条线路的（`SupplySnapshot::host`），而
                // `active_host` 是内核当下在用的 host——判据（`policy::supply_sources`）
                // 会先比对两者，**不同源就拒绝使用**（真机事故：20.29Mbps 的实测
                // 被一次针对别的 host 的 4.03Mbps 探测压住 → 永不升档）。
                adaptive_supply_bps: adaptive_supply.probe_bps,
                adaptive_host: adaptive_supply.host.clone().unwrap_or_default(),
                active_host: nd2.video.active_host.clone(),
                adaptive_latency_ms: adaptive_supply.latency_ms,
                demand_bps,
                measured_video_demand_bps: measured_video_bps,
                current_qn,
                max_qn,
                qualities,
                video: policy::StreamSide {
                    // **必须用 demux 窗**（不含整片预载桶）：桶从 0 顺序预载的
                    // 进度混进 cache_end 会把 seek 后的窗口严重高估，ABR 误判
                    // "余粮充足"不降档、starve 判不出来
                    window_bytes: nd2.video.demux_cache_end.saturating_sub(nd2.video.cache_start),
                    est_bps: nd2.video.est_bps,
                    stalled_sec: now_ms.saturating_sub(video_growth_base) as f64 / 1000.0,
                    in_flight: nd2.video.prefetch_in_flight,
                    // 内核的事实透传（本片已下到文件尾）：策略据此把"不需要下载"
                    // 从"链路死了"里分出来，见 `policy::StreamSide::whole_file_cached`。
                    whole_file_cached: nd2.video.whole_file_cached,
                },
                // "窗口已满"的两个输入（口径见上面的计算块注释）。read_ahead 必须
                // 与内核**实际生效**的值一致：内核只在源构造时读一次环境变量，
                // 见 `playback::video_read_ahead_bytes`。
                video_ahead_bytes,
                video_read_ahead_bytes: video_read_ahead_bytes(),
                audio: policy::StreamSide {
                    window_bytes: nd2.audio.demux_cache_end.saturating_sub(nd2.audio.cache_start),
                    est_bps: nd2.audio.est_bps,
                    stalled_sec: now_ms.saturating_sub(audio_growth_base) as f64 / 1000.0,
                    in_flight: nd2.audio.prefetch_in_flight,
                    // 音频槽同样透传：它只影响诊断展示与"双流对照"的可解释性，
                    // 判据里的排除只看**视频**槽（换源/重开的对象是视频流）。
                    whole_file_cached: nd2.audio.whole_file_cached,
                },
                frozen_ticks: 0,
                starving_ticks: 0,
                healthy_ticks: 0,
                recovered_ticks: 0,
                since_switch_ms: {
                    let t = self.last_source_switch_ms.get();
                    if t == 0 { u64::MAX } else { now_ms.saturating_sub(t) }
                },
                since_downshift_ms: {
                    let t = self.abr_last_downshift_ms.load(Ordering::Relaxed);
                    if t == 0 { u64::MAX } else { now_ms.saturating_sub(t) }
                },
                since_upshift_ms: {
                    let t = self.last_upshift_ms.get();
                    if t == 0 { u64::MAX } else { now_ms.saturating_sub(t) }
                },
                since_reopen_ms: {
                    let t = self.stall_last_reopen_ms.load(Ordering::Relaxed);
                    if t == 0 { u64::MAX } else { now_ms.saturating_sub(t) }
                },
            };
            // —— tick 计数器维护（冻结 / 饥饿 / 充裕）——
            // seek 锁定期不判：seek 后追赶阶段 pos 本来就冻结、供给爬坡失真。
            let seek_lock =
                now_ms.saturating_sub(self.last_seek_at.get()) < SEEK_LOCK_MS;
            snap.seek_locked = seek_lock;
            // —— 链路吞吐估计（治背压钳制：窗口满时 est_bps 只剩消费速率）——
            //
            // 只在**窗口未满**时采样 `supply_bps`（那时内核在全力读 socket，
            // `est_bps` 是真实链路吞吐）；窗口满时不采样（那时的值 ≈ 消费速率，
            // 会污染估计），只在长时间无采样后过期衰减。采样条件、上行/下行
            // 系数、衰减与超时的完整理由见 `policy::LinkThroughput`。
            //
            // 源身份 = URL + 活跃 host + host 代数：任一变化（换源 / 内核换 host
            // / 重开）都让旧链路的估计整份失效重学 —— 换 host 时宿主提交的 URL
            // 可以一个字节不变，所以必须把 `active_host`/`host_epoch` 算进去。
            {
                let source_key = policy::source_identity(
                    p.opened_url(),
                    &nd2.video.active_host,
                    nd2.video.host_epoch,
                );
                let mut tp = self.link_tp.get();
                tp.observe(source_key, &snap);
                // 回填本 tick 的估计：`effective_supply_bps` 在窗口满时读它判升档
                // （窗口未满时判据仍读实测 `supply_bps`，行为与改造前一致）。
                snap.link_estimate_bps = tp.estimate_bps();
                self.link_tp.set(tp);
            }
            if playing && !seek_lock {
                // 位置冻结检测：相邻两个 tick 之间位置几乎不动。
                // 基准**每 tick 都更新**——原写法只在位移足够大时才
                // 重置基准，实际语义变成「自上次重置以来累计前进
                // ≤150ms 就一直累加」，0.3x 以下的慢速播放会被一路
                // 计到触发重开，与注释「连续 tick 位置几乎不动」不符。
                let pos_ms = (pos * 1000.0) as u64;
                let last_ms = self.stall_last_pos_ms.load(Ordering::Relaxed);
                let moved = last_ms != u64::MAX && pos_ms.abs_diff(last_ms) > STALL_MOVE_MS;
                if !moved {
                    self.stall_ticks.fetch_add(1, Ordering::Relaxed);
                } else {
                    self.stall_ticks.store(0, Ordering::Relaxed);
                }
                self.stall_last_pos_ms.store(pos_ms, Ordering::Relaxed);
                // 饥饿 / 充裕 tick 累计（判定标准见 policy 模块注释）
                //
                // **诊断不可信时清零、不累计**：多窗口 / 直播并存时 Erika 的诊断
                // 槽里是**别的流**的数字，宿主用 `diag_trusted` 表达这一点，
                // `decide()` 也会因此在那些 tick 返回 `Hold`——但计数器若照常累加，
                // 等诊断恢复可信时 `starving_ticks` 已经攒够阈值，**下一个 tick 就会
                // 立刻拿这条判据触发一次降档**（一次 60s 冷却的整流重开），而它依据
                // 的是别人的数据。所以不可信时把三个计数一并清零。
                if snap.diag_trusted {
                    if policy::is_starving(&snap) {
                        self.starve_ticks.fetch_add(1, Ordering::Relaxed);
                    } else {
                        self.starve_ticks.store(0, Ordering::Relaxed);
                    }
                    if policy::is_healthy(&snap) {
                        self.healthy_ticks.fetch_add(1, Ordering::Relaxed);
                    } else {
                        self.healthy_ticks.store(0, Ordering::Relaxed);
                    }
                    // 恢复计数（专供清除提示）：判据是「供给够用」而非
                    // 「有 1.3× 富余」，见 policy::is_recovered
                    if policy::is_recovered(&snap) {
                        self.recovered_ticks.fetch_add(1, Ordering::Relaxed);
                    } else {
                        self.recovered_ticks.store(0, Ordering::Relaxed);
                    }
                } else {
                    self.starve_ticks.store(0, Ordering::Relaxed);
                    self.healthy_ticks.store(0, Ordering::Relaxed);
                    self.recovered_ticks.store(0, Ordering::Relaxed);
                }
            } else {
                self.stall_ticks.store(0, Ordering::Relaxed);
                self.starve_ticks.store(0, Ordering::Relaxed);
                self.healthy_ticks.store(0, Ordering::Relaxed);
                self.recovered_ticks.store(0, Ordering::Relaxed);
            }
            snap.frozen_ticks = self.stall_ticks.load(Ordering::Relaxed);
            snap.starving_ticks = self.starve_ticks.load(Ordering::Relaxed);
            snap.healthy_ticks = self.healthy_ticks.load(Ordering::Relaxed);
            snap.recovered_ticks = self.recovered_ticks.load(Ordering::Relaxed);
            let action = policy::decide(&snap);
            // 日志节流：每个 tick 都 format! + channel 发送会在 UI 线程
            // 产生持续分配（diag 内部还要再 format! 一次并 join 临时目录
            // 路径）。Hold 占绝大多数 tick 且无信息量，降为 5s 一次心跳；
            // 任何真实动作立即打印，决策链完整可追溯。
            {
                static HOLD_BEATS: AtomicU32 = AtomicU32::new(0);
                let is_hold = matches!(action, policy::Action::Hold);
                let emit = if is_hold {
                    HOLD_BEATS.fetch_add(1, Ordering::Relaxed) % 10 == 0
                } else {
                    HOLD_BEATS.store(0, Ordering::Relaxed);
                    true
                };
                if emit {
                    // 供给口径只在这里结算一次：`adopted_supply_label` 是**纯措辞**
                    // 函数（见它的注释），喂给它的必须是判据实际采用的那个值。
                    let adopted_bps = policy::effective_supply_bps(&snap);
                    diag(format!(
                        // `片=` 是本行**唯一能把"不需要下载"与"链路死了"分开**的字段：
                        // 两者在 vstall / ratio / 采用供给上完全同形（真机事故：
                        // `vstall=606s` + `采用供给0.00Mbps`，而同一条日志的 perf 行
                        // 写着 `缓冲 前沿18.9/19MB`——其实已经下完了）。
                        "[policy] ratio={:.2} buf={:.1}s vstall={} astal={} frozen={} 片={} 前向窗口{} 链路吞吐{} 自适应估计{} 采用供给{} -> {:?}",
                        if snap.demand_bps > 0.0 {
                            snap.supply_bps / snap.demand_bps
                        } else {
                            0.0
                        },
                        // 缓冲秒口径与判据一致：视频 demux 窗 / **视频档**需求
                        // （不能除含音频的总需求，见 policy::buffer_sec 注释）
                        policy::buffer_sec(&snap.video, policy::cur_video_demand_bps(&snap)),
                        // ★ 已完整缓冲的一侧，停滞秒数打 `∞` 而不是那个无界增长的
                        // 数字（2026-10-06）。
                        //
                        // `stalled_sec` 的定义是"距上次字节增长过了多少秒"。整片
                        // 下完之后字节**永远不再增长** → 这个值 1:1 跟墙钟涨
                        // （实测 astal 14→19→24→29→34→39，每 5s 涨 5s），而同期
                        // 缓冲在正常增长、播放 30fps 稳定。
                        //
                        // 那个数字**语义上像"停滞了 N 秒"、实际上完全正常**，而且
                        // 它只用于展示（判据只看视频槽，见 `audio` 字段注释），所以
                        // 不影响任何决策 —— 但它已经实实在在把排查带偏过一次
                        // （我据此断言"音频管线一直报停滞"，用户也据此认为有卡顿）。
                        // 一个会误导人的诊断字段比没有更糟，所以改成 `∞`。
                        stall_label(&snap.video),
                        stall_label(&snap.audio),
                        snap.frozen_ticks,
                        // 「本片已完整缓冲」是**正面事实**，不是"速度 0 的一种"。
                        // 它为真时 vstall 大、ratio 0、供给 0 全部是预期行为。
                        if snap.video.whole_file_cached {
                            "已完整缓冲"
                        } else {
                            "下载中"
                        },
                        // 窗口满 = 供给信号已被背压钳住，此时升档判据走链路吞吐估计
                        if policy::is_read_ahead_saturated(&snap) {
                            "已满"
                        } else {
                            "未满"
                        },
                        // **估算值必须标 ≈**：`policy::link_estimate_label` 是
                        // 「估算」字样的唯一实现处（日志/面板共用，不会漂移）
                        policy::link_estimate_label(snap.link_estimate_bps),
                        // 自适应层的独立测量（含延迟）：它是判据的**第三源**，
                        // 与上面的宿主记忆估计互相取小（`policy::effective_supply_bps`）。
                        // 摆在这里是为了让"为什么升/不升"能从一条日志里对出来。
                        match snap.adaptive_supply_bps {
                            Some(v) => format!(
                                "={:.2}Mbps@{}（延迟 {}）{}",
                                v / 1_000_000.0,
                                if snap.adaptive_host.is_empty() {
                                    "未知host"
                                } else {
                                    &snap.adaptive_host
                                },
                                snap
                                    .adaptive_latency_ms
                                    .map(|ms| format!("{ms:.0}ms"))
                                    .unwrap_or_else(|| "未知".to_string()),
                                // **host 校验的可见化**（真机事故的验收点）：与当前
                                // 活跃 host 不同源时判据**不会**采信它——日志里直接
                                // 打出"跨线路已忽略"，就能确认压制不再发生。
                                if host_matches(
                                    &snap.active_host,
                                    &snap.adaptive_host
                                ) {
                                    "·同源"
                                } else {
                                    "·跨线路已忽略"
                                }
                            ),
                            None => "=未知（跳过）".to_string(),
                        },
                        // 「采用供给」的措辞与判据共用一处实现：
                        // 整片已缓冲完时它会说「已完整缓冲」，而不是"0.00Mbps"
                        // （不许把"不需要"显示成"没有了"）。
                        policy::adopted_supply_label(&snap, adopted_bps),
                        action
                    ));
                }
            }
            match action {
                policy::Action::Hold => {}
                policy::Action::SwitchHost { note_host_error } => {
                    self.last_source_switch_ms.set(now_ms);
                    // 换 host = 换了一条链路（另一个 CDN 节点/另一条路径）：吞吐
                    // 估计立即失效，由新 host 的填窗期重新学习。指纹（含
                    // `active_host`/`host_epoch`）下一 tick 也会得出同一结论，
                    // 这里显式做一次是为了让"同 tick 内刚换完 host"不可能拿旧
                    // 链路的速度去判升档。
                    let mut tp = self.link_tp.get();
                    tp.reset();
                    self.link_tp.set(tp);
                    // 视频槽（slot 0）请求内核换 host：只换 URI、缓存零丢失，
                    // 对用户无感知——不置 buffering、不动 PlayState。音频槽
                    // 正常（双流对照成立）才走到这里，音频不动。
                    let switched = request_host_switch(0);
                    // 记分放在请求之后、且仅在内核确实受理时：否则槽位缺失等
                    // 异常情况下会白白给一个健康 host 记失败分。
                    if note_host_error && switched {
                        let cur = p
                            .opened_url()
                            .map(|s| s.split('#').next().unwrap_or(s).to_string());
                        if let Some(url) = cur {
                            video::note_host_error(&url);
                        }
                    }
                    diag(format!(
                        "[policy] 换 host：视频停滞 {:.0}s / 音频停滞 {:.0}s → 请求内核切换（生效={switched}）@{pos:.1}s",
                        snap.video.stalled_sec, snap.audio.stalled_sec
                    ));
                }
                policy::Action::Downshift { to_qn } => {
                    self.abr_last_downshift_ms.store(now_ms, Ordering::Relaxed);
                    self.starve_ticks.store(0, Ordering::Relaxed);
                    // **「升档过高」的证据 → 立刻下调链路吞吐估计**。
                    //
                    // 这次降档要么紧跟在一次升档之后（估计偏高 → 升上去就饿），
                    // 要么链路整体变差——两种情况下估计都已与实际不符。不在这里
                    // 打折的话，估计会一直停在偏高的值上，等 20s 升档保护期一过
                    // 又被拿去判升档 → 升-饿-降乒乓（用户明确担心的抖动）。
                    //
                    // 传入**本 tick 的实测供给**作上限依据：降档时窗口必然不满
                    // （饥饿要求缓冲 <2s，与"窗口满"互斥），此刻 `supply_bps` 是
                    // 可信的到达速率——`penalize` 用它做上限，一次就把虚高的历史
                    // 峰值拉回现实（只靠减半要连抖 5~6 次才降到门槛下）。
                    let mut tp = self.link_tp.get();
                    tp.penalize(snap.supply_bps);
                    self.link_tp.set(tp);
                    // 降档同样是全量重开（set_qn）：新源起速期供给低、
                    // 窗口小，必须重置爬坡宽限起点与双流停滞基准，否则
                    // 起速期会被当成「停滞/饥饿」反复误判。与下方
                    // ReopenFrozen 分支处理保持一致。
                    self.source_opened_at_ms.store(now_ms, Ordering::Relaxed);
                    self.last_video_growth_ms.set(now_ms);
                    self.last_audio_growth_ms.set(now_ms);
                    let nq_label = snap
                        .qualities
                        .iter()
                        .find(|(q, _)| *q == to_qn)
                        .map(|(_, l)| l.clone())
                        .unwrap_or_else(|| format!("qn={to_qn}"));
                    self.switch_notice =
                        Some(format!("网速不足，自动降到「{nq_label}」以保证流畅播放…"));
                    diag(format!(
                        "[policy] 降档 {current_qn} -> {to_qn}（供给 {:.0}Kbps < 需求 {:.0}Kbps，缓冲 {:.1}s）",
                        supply_bps / 1000.0,
                        demand_bps / 1000.0,
                        // 缓冲秒与判据同口径：视频窗 / 视频档需求
                        policy::buffer_sec(&snap.video, policy::cur_video_demand_bps(&snap))
                    ));
                    qn_action = to_qn;
                }
                policy::Action::Upshift { to_qn } => {
                    // 只记升档锚点：不再重置降档锚点（否则升档选错要
                    // 等满 60s 降档冷却才能降回来）
                    self.last_upshift_ms.set(now_ms);
                    self.healthy_ticks.store(0, Ordering::Relaxed);
                    // 升档同样全量重开，重置爬坡宽限与停滞基准（同降档）
                    self.source_opened_at_ms.store(now_ms, Ordering::Relaxed);
                    self.last_video_growth_ms.set(now_ms);
                    self.last_audio_growth_ms.set(now_ms);
                    self.switch_notice = Some("正在切换画质…".to_string());
                    // 判据吞吐要**如实标注**：窗口满时判据用的是**估算的**填窗
                    // 吞吐（不是测量值），必须标 `≈`；窗口未满时才是实测供给。
                    let judge = if policy::is_read_ahead_saturated(&snap) {
                        format!(
                            "窗口满→按记忆的填窗吞吐 {} 判",
                            policy::link_estimate_label(snap.link_estimate_bps)
                        )
                    } else {
                        format!("实测供给 {:.0}Kbps", supply_bps / 1000.0)
                    };
                    diag(format!(
                        "[policy] 升档 {current_qn} -> {to_qn}（{judge} 持续充裕 30s，缓冲 {:.1}s）",
                        // 缓冲秒与判据同口径：视频窗 / 视频档需求
                        policy::buffer_sec(&snap.video, policy::cur_video_demand_bps(&snap))
                    ));
                    // 这里**不**重置吞吐估计：升档不是"估计被证伪"的证据（可能
                    // 只是用户网络真的变好了）。新源重开后若指纹变化会自动失效；
                    // 若升上去确实饿死，降档路径的 `penalize` 会立刻改口。
                    qn_action = to_qn;
                }
                policy::Action::ReopenFrozen => {
                    // 整流重开当前源（最昂贵的动作）：网络瞬断/连接挂起时
                    // Erika 要等 60s body 超时才报 Error，主动重开让恢复的
                    // 网络立即续播。先 pause_rendering（open 期竞态防护，
                    // 与 open-effect 同款时序），100ms 后恢复渲染。
                    //
                    // 同上：只取重开所需的两个 URL，不 clone 整模型
                    let dash_urls = {
                        let guard = self.detail.lock().unwrap();
                        guard.as_ref().and_then(|d| match (&d.dash_video_url, &d.dash_audio_url) {
                            (Some(v), Some(a)) => Some((v.clone(), a.clone())),
                            _ => None,
                        })
                    };
                    // ── 候选链必须先在**后台**备好（同 `maybe_open` / 自愈换源）──
                    // 未命中 → 只起准备 + 本拍不重开：**刻意不动任何 stall 记账**
                    //（`stall_last_reopen_ms` / `stall_ticks` / 吞吐与增长基准），
                    // 下一拍 poll 会重新走到本分支再试。代价只是"晚几百 ms 重开"，
                    // 换来的是**绝不冻住界面**（在 UI 线程现算测速 = 界面整块空白）。
                    let reopen = match dash_urls {
                        Some((v, a)) => match peek_candidates(&v, Some(&a)) {
                            Some(prepared) => Some((v, a, prepared)),
                            None => {
                                Self::ensure_sources_prepared(
                                    cx,
                                    &self.prep_inflight,
                                    &v,
                                    Some(&a),
                                );
                                diag(
                                    "[policy] 候选链后台准备中 → 本拍不重开（stall 记账保持不变，下一拍再试）",
                                );
                                return;
                            }
                        },
                        None => None,
                    };
                    // **只有真的重开才做这些记账**：原来写在分支开头，于是"本拍
                    // 没重开"也会把冻结判定推后一整轮（重开被推迟好几秒）。
                    self.stall_last_reopen_ms.store(now_ms, Ordering::Relaxed);
                    self.stall_ticks.store(0, Ordering::Relaxed);
                    // 整流重开 = 全新的连接（可能还是新 host）：吞吐估计失效重学。
                    let mut tp = self.link_tp.get();
                    tp.reset();
                    self.link_tp.set(tp);
                    // 刷新源打开时刻与双流增长基准：重开后新源从 0 重新
                    // 累计下载，沿用旧基准会把起速期误判成停滞 → 又被判
                    // 饥饿 → 转圈循环
                    self.source_opened_at_ms.store(now_ms, Ordering::Relaxed);
                    self.last_video_growth_ms.set(now_ms);
                    self.last_audio_growth_ms.set(now_ms);
                    diag(format!("[policy] 位置冻结 20s 且供给≈0 → 重开当前源 @{pos:.1}s"));
                    // URL 缺失时 `reopen` 为 None：此处根本没调过
                    // pause_rendering，直接跳过即可（无需 resume 兜底）
                    if let Some((v, a, prepared)) = reopen {
                        p.pause_rendering();
                        // 与 `maybe_open` 同一套欠账语义：ResumeRender 定时器若注册
                        // 失败（下面 `if let Ok` 的 else 分支），配对恢复就永远不来
                        // → 画面冻结；置位后由 `poll_tick` 兜底补做。
                        self.pending_render_resume.set(true);
                        // 同上：画质档沿用 `video_qn`（换源不改画质）。
                        let open_qn = self.video_qn.load(Ordering::Relaxed);
                        match p.open_dash_for_qn(&v, &a, open_qn, &prepared) {
                            Ok(()) => {
                                self.open_in_flight.set(true);
                                // 续播标记：新源 Ready 后补 play + seek（由 50ms
                                // 就绪探测链在内核就绪那一拍接手，poll 兜底）。
                                // 新的一条流 → 上一轮的 seek 记账作废。
                                self.resume_seek_sent.set(false);
                                self.resume_after_heal.store(true, Ordering::Relaxed);
                                self.heal_resume_pos_ms
                                    .store((pos.max(0.0) * 1000.0) as u64, Ordering::Relaxed);
                                // 100ms 后恢复渲染（原一次性 timer；新库走
                                // set_timeout 自唤醒，`opened_once` 由收尾消息置位）。
                                // 这里**不能**调 `self.arm_one_shot(..)`：本方法正持有
                                // `self.player` 的 `RefMut`（`guard`），再借 `&mut self`
                                // 会被借用检查拒绝 → 直接用 `cx.set_timeout` 注册，
                                // 并把 timer 收进同一个 `one_shot_timers` 注册表
                                //（容量 16、淘汰最旧，与 arm_one_shot 同款）。
                                self.one_shot_timers.push((
                                    ONE_SHOT_TID.fetch_add(1, Ordering::Relaxed),
                                    cx.set_timeout(
                                        Duration::from_millis(100),
                                        PlayerMsg::ResumeRender,
                                    ),
                                ));
                                while self.one_shot_timers.len() > 16 {
                                    // 被淘汰的 timer Drop 即取消（`#[must_use]` → 显式丢弃）
                                    let _ = self.one_shot_timers.remove(0);
                                }
                            }
                            Err(e) => {
                                diag(format!("[policy] 重开提交失败: {e}"));
                                p.resume_rendering();
                                self.pending_render_resume.set(false);
                            }
                        }
                    }
                }
                policy::Action::NotifySlow { clear } => {
                    if clear {
                        // 清除条件已改为 recovered_ticks，清零它而非
                        // healthy_ticks（后者归升档逻辑自行维护）
                        self.recovered_ticks.store(0, Ordering::Relaxed);
                        if self.net_notice_active.swap(false, Ordering::Relaxed) {
                            self.switch_notice = None;
                            diag("[policy] 供给恢复 → 清除网络提示");
                        }
                    } else if !self.net_notice_active.swap(true, Ordering::Relaxed) {
                        // 不暂停（用户定规）：缓冲不足也保持播放态，内核
                        // 缓冲耗尽后自然定格末帧等数据，到位自动续播
                        // 文案**不再建议"降低画质 / 更换镜像"**：
                        // ① 自动画质关闭（用户在画质菜单里手选了档位）时降档根本
                        //    不会执行——条建议等于让用户去点一个我们不会做的动作；
                        // ② 这两种动作都会触发一次**整流转重开**（丢缓冲、时钟归零、
                        //    秒级黑屏），比"等几秒缓冲"更伤体验；
                        // ③ 默认线路策略是跟随 B 站调度，"换镜像"已属高级设置。
                        // 如实描述状态即可；提示本身有 6s 兜底淡出（见 poll 开头）。
                        self.switch_notice =
                            Some("网络较慢，正在缓冲，稍后自动继续播放…".to_string());
                        diag("[policy] 显示网络较慢提示");
                    }
                }
            }
            // —— 进度心跳（每 5s 落盘，PiliPlus 同款节奏）——
            // 切视频/关窗时已有进度保存，但崩溃/强杀/断电会丢掉整个
            // 会话的进度；心跳把丢失窗口压到 ≤5s。只在播放中写（暂停
            // 时位置不变，重复写无意义）。
            // 锚点是**实例字段**：进程级 static 下两个窗口互相重置节流，
            // 各自的丢失窗口被拉长。
            {
                let wall_ms = wall_now_ms();
                if playing
                    && wall_ms.saturating_sub(self.last_progress_save_ms.get()) >= 5_000
                {
                    self.last_progress_save_ms.set(wall_ms);
                    let bvid = self.detail.lock().unwrap().as_ref().map(|d| d.bvid.clone());
                    if pos > 10.0
                        && let Some(bvid) = bvid
                    {
                        // 心跳走**后台落盘**（`queue_progress_save`）：旧实现在
                        // UI 线程同步 create_dir_all + 写临时文件 + rename，
                        // 每 5s 一次、磁盘慢时是毫秒级整窗卡顿。
                        queue_progress_save(&bvid, pos);
                        // 服务端上报由 poll 的 15s 路径负责（见
                        // report_watch_progress 既有调用点），不在此重复
                    }
                }
            }
            // `last_value_at` 由 Slider 回调以墙钟写入（见下方注释），此处
            // 读取必须同用墙钟，不能用策略单调时钟（否则差值错乱、拖拽
            // 检测失效）。策略锚点（*_GROWTH_MS / last_seek_at / 各冷却）
            // 都在本方法内以单调时钟读写，互不影响。
            let value_age = wall_now_ms().saturating_sub(self.last_value_at.get());
            let dragging = value_age < 1200;
            // seek 未落定（显示位置锁在目标值）＝仍有画面要出：暂停态下渲染
            // 循环会因"空闲"停表（见 `Player::tick`），这里据此续期。
            let seek_pending = !dragging
                && now_ms.saturating_sub(self.last_seek_at.get()) < SEEK_LOCK_MS
                && (pos * 1000.0) as u64 + 800 < self.last_seek_target.get();
            let shown_pos = if dragging {
                self.last_shown_pos.get() as f64 / 1000.0
            } else {
                // seek 后位置锁定：seek 命令异步执行（demux 等预取段）、
                // 播放器从目标前关键帧追赶，期间 position 仍是旧值。
                // 直接覆盖会把进度条拉回旧位置（"拖拽跳回去"）。seek 后
                // 一段时间内、播放器未追上目标时，显示 seek 目标；
                // 追上目标或超时后恢复跟随真实位置。
                let pos_ms = (pos * 1000.0) as u64;
                let seek_age = now_ms.saturating_sub(self.last_seek_at.get());
                let seek_target = self.last_seek_target.get();
                if seek_age < SEEK_LOCK_MS && pos_ms < seek_target {
                    seek_target as f64 / 1000.0
                } else {
                    self.last_shown_pos.set(pos_ms);
                    pos
                }
            };
            // 暂停态续期：拖拽中 / seek 未落定期间不断开渲染窗口，保证新位置
            // 的画面一定被渲染出来（窗口过期就停表，不会再补帧）。
            if !playing && (dragging || seek_pending) {
                p.request_render();
            }
            // 拖拽停止 → 一次性 seek 到最终拖拽位置。
            // on_pointer_released 会被 WinUI Slider 标记为已处理而不触发，
            // 不能依赖指针事件——用值变化停顿来判定松手。
            //
            // **主路径已经是 `commit_drag_release`**（值停稳
            // `DRAG_RELEASE_IDLE_MS` 后由短定时器直接提交，见那里的文档）。
            // 这一段是**兜底**：万一短定时器被借用冲突挡掉（`commit_drag_release`
            // 会把 `drag_active` 还原成 true），或拖动结束时刻恰好挨着本 tick，
            // 就由 500ms 轮询接住。两处共用 `drag_active` 做去重，不会重复 seek。
            //
            // 判据阈值与短定时器**必须同一个常量**：曾经这里写死 600，配合
            // 500ms 轮询相位把"松手 → 下发 seek"拖到最坏 1.1 秒（真机实测均值
            // 880ms）。阈值调小后即便走兜底路径，等待也有界。
            if value_age > DRAG_RELEASE_IDLE_MS && self.drag_active.replace(false) {
                let target_ms = self.last_shown_pos.get();
                let pos_ms = (pos * 1000.0) as u64;
                if target_ms.abs_diff(pos_ms) > 800 {
                    let target = target_ms as f64 / 1000.0;
                    // 记录 seek 目标供 shown_pos 进度条锁定（seek 期间
                    // position 仍是旧值，覆盖会导致进度条跳回）
                    self.last_seek_at.set(now_ms);
                    self.last_seek_target.set(target_ms);
                    p.seek(target);
                }
            }
            let key = (playing as u64) << 63 | (shown_pos as u64);
            // 键相同 = 播放态与显示位置都没变（暂停）→ 本 tick 无需重写
            // `play_state`（避免无变化的重渲染）。注意这是**窗口实例**字段：
            // 两个播放窗口各自去重，不会互相把对方的 tick 判成"无变化"。
            //
            // ⚠️ **只跳过"状态写入"，绝不能在这里 `return`。**
            // 本 tick 由 `policy::decide` 产出的画质动作（`qn_action`）要到
            // 函数尾部才执行，而它的**副作用早已发生**：`abr_last_downshift_ms`
            // 已记账、`starve_ticks` 已清零、界面上已经弹过"网速不足，自动降到
            // 「720P」…"。弱网卡顿恰恰就是"位置完全冻结"的场景——键恒定会让
            // 旧写法每 tick 都在这里 return → `switch_qn_request` **永不执行**
            // → 提示说降了、画质永远不降，而且 60s 降档冷却内不会再降
            //（`ReopenFrozen` 只在供给低于死亡阈值时兜底，"慢而未死"的区间
            // 完全没有兜底）。所以这里改成"跳过写入"而不是"跳过整个 tick"。
            if key != self.poll_last_key.get() {
                self.poll_last_key.set(key);
                let cur = PlayState {
                    is_playing: playing,
                    position: shown_pos,
                    duration: dur,
                    volume: p.volume(),
                    // 倍速从 ref 读（默认 PlayState::default() 会把
                    // rate 重置回 1.0，按钮跳回"1.00x"）
                    rate: self.rate_ref.get(),
                    // 弹幕开关尊重用户 toggle（从 ref 读，而非硬编码 true）
                    danmaku_on: self.danmaku_enabled.get(),
                    // 缓冲中：open/拉流未就绪（时长未知且未播放）。
                    // 读最新 opened 值（Cell）——若用快照会永远停在
                    // 创建时的 false，导致"缓冲中"从不显示
                    buffering: !playing && dur <= 0.0 && self.opened_once.get(),
                };
                // 程序更新 Slider：记录时间戳与目标值。reconciler 在下一 UI 帧
                // 异步应用 Slider.Value，on_value_changed 那时才触发——布尔标志会
                // 提前复位，必须用时间戳让回调识别程序刷新（循环播放根因）。
                // 同时存目标值：全屏渲染卡顿导致应用延迟 >250ms 时时间戳判定
                // 失效，on_value_changed 用值匹配兜底识别程序刷新。
                // 两个锚点只在**真正下发新声明值**的 tick 刷新：没下发就没有
                // 新的 ValueChanged，刷新时间戳/目标值只会让判定窗口白白张开。
                self.last_prog_update_at.set(now_ms);
                self.last_prog_value.set((shown_pos * 1000.0) as u64);
                self.play_state = cur;
            }
            // —— 「缓冲中」转圈：判据是**画面真的停了**，不是"内核在读字节" ——
            //
            // 本段上一版把内核源侧等待信号直接当缓冲显示：
            //     let transient_wait = slot0.transient_wait || slot1.transient_wait;
            //     if transient_wait { self.play_state.buffering = true; }
            // 等于把「某个源槽这次读字节失败」错当成「播放已经停住」。用户
            // 2026-09-14 反馈的"画面在正常播放，中间时不时转蓝色小圈圈"就是它：
            // 转圈（在等数据）与位置推进（画面没停）自相矛盾。
            //
            // 两者为什么不等价（证据都在 Erika 侧）：
            // · `HttpRangeSource::read_range_with_transient_wait`：一次读失败就置位，
            //   然后按 `HTTP_TRANSIENT_RETRY_DELAY`(300ms) 重试，重试成功立刻清位。
            //   → 任何一次 CDN 抖动都会留下 ≥300ms 的 `transient_wait=true` 窗口，
            //   与"画面动没动"无关；且重试一成功就清位，表现正是"时不时闪一下"。
            // · `update_source_wait_buffering` 的文档写明这一路"只发事件、**不动
            //   时钟**（媒体位置会因音频供不上而自然停住，位置冻结由宿主策略层
            //   照常观察）"——等待期内播放时钟照走，位置会继续推进。
            // · 槽是**每个源各自**的（video=0 / audio=1），旧写法 `||` 求或：音频槽
            //   等待（音频有独立队列、水位足够）也会点亮整屏转圈，而画面正常播。
            // · 真正"停了"只有一个信号：引擎进入 buffering 时**暂停播放时钟**
            //   （`VideoPlaybackEngine::begin_buffering_at` → `clock.pause`），宿主
            //   读到的 `p.position()`（`Player::current_media_time` →
            //   `playback_clock`）随之冻结。
            //
            // 所以判据改为**播放位置真的不推进**：直接读 policy 段每 tick 维护的
            // `stall_ticks`（位置连续多少个 500ms tick 前进 ≤ `STALL_MOVE_MS`；
            // 未播放与 seek 锁定期间会被清零，见 `STALL_MOVE_MS` 的说明）。
            // 判据本身是纯函数 `buffering_spinner_visible`：
            // · **不显示**：位置在推进（哪怕某个槽在等字节）、未播放/已暂停、
            //   或冻结不足 `BUFFERING_FROZEN_TICKS`(≈1s)；
            // · **显示**：播放中且位置冻结达到该阈值（真的卡住）。
            //
            // ⚠️ 必须每 tick 采样、不能塞进上面 `key !=` 的去重块：冻结期的表现
            // 恰恰就是"位置不变 → key 不变"，塞进去等于永不采样；反过来，点亮后
            // 若只在 key 变化时重算，位置冻结期间那次点亮又会永远关不掉。
            // 本段与 key 无关，每 tick 独立判定。
            let frozen_ticks = self.stall_ticks.load(Ordering::Relaxed);
            if buffering_spinner_visible(playing, frozen_ticks) {
                if !self.play_state.buffering {
                    // 只在"熄灭 → 点亮"的跳变上打点（每 500ms 一次 format! + 日志
                    // 落盘会打扰 UI 线程）。源侧两槽的等待信号只在打点时读一次，
                    // 用来区分"在等字节"与"时钟已停"——它们**不参与**显示判定。
                    diag(format!(
                        "[buffer] 位置冻结 {frozen_ticks} tick → 显示缓冲转圈（源等待={} 位置={shown_pos:.1}s）",
                        source_diag_snapshot_slot(0).transient_wait
                            || source_diag_snapshot_slot(1).transient_wait
                    ));
                }
                self.play_state.buffering = true;
            } else if self.play_state.buffering && playing && dur > 0.0 {
                // 关灯：位置恢复推进（或冻结不足阈值）时，把本段点亮的转圈灭掉，
                // 否则会一直转。`playing && dur > 0` 说明这一拍"有得播"，此时上面
                // `key !=` 块算出的 buffering 必为 false（它要求 `!playing &&
                // dur <= 0`），所以为真的 buffering 不来自那次重算。
                //
                // 同 tick 内 `start-gate`（起播窗口未达门槛）也会置 true，而那时
                // `playing` 可能已被内核 auto-play 置真——这种边界情况下这里同样会
                // 灭掉它；无害：下一 tick 若位置真的不推进，本段会立刻重新点亮
                //（"位置冻结"才是该转圈的判据）。其余 buffering 来源（open/拉流
                // 未就绪、Error 自愈换源）都发生在 `playing == false` 时，不受影响。
                self.play_state.buffering = false;
            }
        }
        drop(guard);
        // 画质动作（policy 降/升档）：换源拉流要拿 `&mut self` 与 cx，
        // 必须等 player 借用释放后再执行。
        //
        // 来源必须标成 `QnSource::Policy`：这条路是**策略自己的动作**，
        // 不等于用户的定规——写成 Manual 就会在第一次自动降档时把自动模式
        // 关掉，ABR 从此静默停摆（见 `QnSource` 的注释）。
        if qn_action != 0 {
            self.switch_qn_request(qn_action, QnSource::Policy, cx);
        }
    }
}
// ===================== 渲染快照 + 渲染主体 =====================

/// 一次渲染所需的只读数据快照。
///
/// 旧实现的 `player_window(cx, bvid) -> Element` 是一个巨大的自由函数，直接从
/// 各 `HookRef` 借用渲染数据（`comments.borrow().lock()` 等）并当场构建元素树。
/// 新版把渲染拆成 `render_body` + 若干 `fn xxx(&self, cx, data) -> View` 方法，
/// 共享的渲染期快照集中在这里：`render_body` 组装一次，各分区函数按引用读取
/// （避免每个子函数各自加锁/克隆，也避免渲染期持锁跨函数）。
struct PlayerUiData {
    /// 当前视频详情（渲染期快照；`None` = 详情尚未就绪，渲染黑底占位版式）。
    /// 用 `Arc` 承载：详情每个渲染期只**深拷贝一次**（`Arc::new`），
    /// `render_body` 里再用到它就是 O(1) 的 Arc clone——旧实现同一个模型
    /// 深拷贝两遍（`PlayerUiData.detail` + 局部 `detail_data`），而模型含
    /// `related`（20~40 项多 String）/`pages`/`collection`/`qualities`，
    /// 播放中每 500ms 一次重渲染 = 每秒上千次 String 分配。
    detail: Option<Arc<VideoDetailModel>>,
    /// 详情请求状态（旧 `detail_mutation`）：仅就绪/失败两态用于渲染判定
    detail_state: ReqState<()>,
    /// 网络诊断快照（每 500ms 轮询写入）
    net: NetworkDiag,
    /// 内核性能统计快照（每秒一次；仅在诊断浮层开着时更新，见 `PlayerMsg::Fps`）
    stats: DiagSnapshot,
    /// 进度条"已缓冲到的位置"（秒；PiliPlus `stream.buffer` 等价）
    buffered_secs: f64,
    /// 主评论列表（`Arc` 快照：写侧整体替换内层 Arc，渲染侧只 clone 一次
    /// Arc——旧实现每次渲染深拷贝整个 Vec，上限 `COMMENTS_CAP`=300 条 ×
    /// 每项 4 个 String）
    comments: Arc<Vec<CommentItem>>,
    /// 主评论总数
    comment_total: u64,
    /// 主评论是否正在拉取
    comment_loading: bool,
    /// 评论排序：0=热度（默认，like）｜1=时间（官方时序）——排序 chip 高亮用
    comment_sort: u32,
    /// 评论错误（后台线程写入的 Arc 槽；渲染期读快照）
    comment_error: Option<String>,
    /// 楼中楼下钻：当前根评论（`None` = 未下钻）
    thread_open: Option<CommentItem>,
    /// 楼中楼回复列表（`Arc` 快照，同 `comments`）
    thread_replies: Arc<Vec<CommentItem>>,
    /// 楼中楼回复总数
    thread_total: u64,
    /// 楼中楼是否已到底
    thread_is_end: bool,
    /// 楼中楼是否正在拉取
    thread_loading: bool,
    /// 收藏夹是否正在拉取
    fav_loading: bool,
    /// 空降助手手动跳过片段（uuid, start, end, label）
    sb_manual: Option<(String, f64, f64, String)>,
}

impl PlayerWindow {
    /// 播放窗口主渲染（旧 `player_window(cx, bvid) -> Element` 的渲染段）。
    ///
    /// 结构：
    /// 1. **detail 未就绪**：立即进播放页（PiliPlus 式）——版式与正常布局完全
    ///    一致（左列播放器 STAR + 简介区占位 + 右列 400），只有加载失败才提示。
    /// 2. **正常布局**：左右两列 grid（左 = 播放器星号行 + 信息区固定行，
    ///    右 = 相关视频/评论 tab），叠加层 = 标题栏 / FPS 面板 / 流诊断大浮窗 /
    ///    空降助手 Toast / 手动跳过按钮。
    /// 窗口根叠放：`body` + 标题栏等叠加层 + **图片全屏查看器**（最后画 = 最上层）。
    ///
    /// 抽出来是因为 `render_body` 有**两处**早退（加载中 / 加载失败）各自组了
    /// 一遍根 Grid —— 查看器这类"整个窗口都该盖住"的浮层如果只在正常分支挂，
    /// 加载失败时点开评论附图就没人接（虽然那时评论区也不存在，但少一条分支就
    /// 少一处将来漏改的地方）。
    fn root_stack(
        &self,
        body: View,
        title_bar: windows_reactor::TitleBar,
        cx: &mut ViewContext<Self>,
    ) -> View {
        Grid::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .children((
                body,
                title_bar,
                // ⚠️ 顺序即叠放次序：查看器**必须最后**，否则会被标题栏/正文压住。
                self.image_viewer_layer(cx),
            ))
            .into()
    }

    /// 图片全屏查看器浮层（未打开时是**固定存在的空层**，不是 `View::empty`）。
    ///
    /// 为什么"固定存在的空层"：reactor 在同一位置换元素类型（`Button` ↔
    /// `Border` ↔ `View::empty`）会触发它的 mirror 跟踪 bug（本文件多处注释提到
    /// "外层固定元素类型 + 内层动态"这个套路）。这里外层恒为 `Border`，只有内层
    /// 在「图片 / 空内容」之间切换，避开这个问题。
    fn image_viewer_layer(&self, cx: &mut ViewContext<Self>) -> View {
        let inner: View = match &self.image_viewer {
            None => StackPanel::new().into(),
            Some(url) => {
                // 保存结果提示。**先算成局部量**再进 `children(..)`：写在
                // `map_or_else` 闭包里的话，闭包要同时返回 `Border` 与
                // `StackPanel::new().into()` 两种类型，只能靠 `.into()` 让编译器猜 ——
                // 而闭包体内的链式调用全是 `impl Trait` 返回值，猜错时报的
                // "type annotations needed" 指向闭包本身，完全看不出是哪一层
                // 需要标注。提成局部量后类型是显式的。
                let saved_hint: View = match &self.image_saved_hint {
                    None => StackPanel::new().into(),
                    Some(h) => Border::new()
                        .background(Color {
                            a: 235,
                            r: 0x1a,
                            g: 0x1c,
                            b: 0x22,
                        })
                        .corner_radius(6.0)
                        .padding(Thickness::new(12.0, 6.0, 12.0, 6.0))
                        .content(
                            caption(h)
                                .foreground(Color {
                                    a: 255,
                                    r: 0xFF,
                                    g: 0xFF,
                                    b: 0xFF,
                                })
                                .max_lines(2)
                                .text_trimming(TextTrimming::CharacterEllipsis),
                        )
                        .into(),
                };
                // 点遮罩关闭。**遮罩与图片分层**：图片在上一层的 Grid 里居中，
                // 遮罩铺满 —— 若把关闭事件挂在同一个铺满的 Border 上，
                // 点图片也会冒泡到它（命中最深的是图片控件，但 Border 的指针释放
                // 仍会收到），于是"点图关闭"而不是"点空白关闭"。
                Grid::new()
                    .rows([GridLength::Star(1.0)])
                    .columns([GridLength::Star(1.0)])
                    .children((
                        // 遮罩：点击 = 关闭。
                        // ⚠️ 用 `on_pointer_released` 而不是 `on_tapped`：
                        // 附件按钮那边已经证实 `on_tapped` 在本项目里**点了没反应**
                        // （Tapped 路由事件需要显式订阅）。指针释放事件是本文件
                        // 到处在用的可靠路径（UP 头像进空间就是这么做的）。
                        Border::new()
                            .background(Color {
                                a: 230,
                                r: 0x00,
                                g: 0x00,
                                b: 0x00,
                            })
                            .horizontal_alignment(HorizontalAlignment::Stretch)
                            .vertical_alignment(VerticalAlignment::Stretch)
                            .on_pointer_released(
                                cx.callback(|_info: PointerEventInfo| PlayerMsg::CloseImage),
                            ),
                        // 主体：图片（居中）+ 右上角「保存」按钮。
                        //
                        // 按钮**必须比图片后画**才能压在上面（同一格叠放，顺序即
                        // 叠放次序）；它自己不吃点击是因为图片区在内层、按钮的命中
                        // 测试区域只有自己那 40×32。
                        Border::new()
                            .padding(48.0)
                            .horizontal_alignment(HorizontalAlignment::Center)
                            .vertical_alignment(VerticalAlignment::Center)
                            .content(
                                Grid::new()
                                    .rows([GridLength::Star(1.0)])
                                    .columns([GridLength::Star(1.0)])
                                    .children((
                                        // 图片：**原图**（不设 `decode_width`），
                                        // `Uniform` 等比缩放到窗口内 —— 用户点进来
                                        // 就是要看清细节，按缩略图的解码宽度渲染等于
                                        // 白点。
                                        Image::new()
                                            .source(display_uri(url))
                                            .map(|img| img.stretch(Stretch::Uniform))
                                            .unwrap_or_else(|_| Image::new()),
                                        // 「保存」（用户 2026-09-29："点开大图之后要能
                                        // 保存"）。**一键存到图片库**而不是弹
                                        // "另存为"：reactor 没有 `FileSavePicker`，
                                        // 手搓 Win32 `IFileSaveDialog` 要引 COM + STA
                                        // + 文件系统对话框；而且用户点的是评论区一张
                                        // 表情，他要的是"存下来"而不是"挑目录"。
                                        Button::new()
                                            .style(ButtonStyle::Accent)
                                            .corner_radius(CornerRadius::uniform(
                                                Self::CONTROL_RADIUS_PX,
                                            ))
                                            .width(40.0)
                                            .height(32.0)
                                            .padding(Thickness::uniform(0.0))
                                            .horizontal_alignment(HorizontalAlignment::Right)
                                            .vertical_alignment(VerticalAlignment::Top)
                                            .on_click(cx.message(PlayerMsg::SaveImage(url.clone())))
                                            .content(SymbolIcon::new().symbol(Symbol::Save))
                                            .tooltip("保存到图片库"),
                                        // 保存结果提示（用户要知道存到哪了）。
                                        //
                                        // 固定元素类型 + 内层在「有提示 / 无提示」之间
                                        // 切（外层恒为 `Border`）——本文件反复踩过
                                        // "同位置换元素类型触发 mirror 跟踪" 的坑。
                                        Border::new()
                                            .horizontal_alignment(HorizontalAlignment::Center)
                                            .vertical_alignment(VerticalAlignment::Bottom)
                                            .content(saved_hint),
                                    )),
                            ),
                    ))
                    .into()
            }
        };
        Border::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .content(inner)
            .into()
    }

    fn render_body(&self, cx: &mut ViewContext<Self>) -> View {
        // 缓冲前沿推进（单调峰值，视频 + 音频）：控制条缓存条、诊断小浮窗与大
        // 面板共用同一口径，必须先于 `PlayerUiData` 构造。
        self.advance_cache_frontier();
        // 详情快照：**只 `Arc::clone`（O(1)）**，绝不深拷贝模型——渲染期每帧
        // （播放中 4~6 次/s）都要拿一份，模型含 `related`/`pages`/`collection`/
        // `qualities`，深拷贝是 40~80 次堆分配。写侧整体替换（`update_detail`
        // 写时复制），所以拿到手的 `Arc` 一定是完整一致的快照。
        let detail_snapshot: Option<Arc<VideoDetailModel>> = self
            .detail
            .lock()
            .unwrap()
            .as_ref()
            .map(Arc::clone);
        // ===================== 渲染 =====================
        // detail 未就绪：**立即进播放页**（PiliPlus 式——点击卡片直接看到播放器，
        // 加载全程在后台，不做"正在加载视频"转圈页）。**版式与正常布局完全一致**
        // （左列播放器 STAR + 简介区 + 右列 400），播放器区黑底占位——不会出现
        // 占位播放器占满整个窗口、详情区被挤没的版式跳变。只有加载失败才提示。
        let data = PlayerUiData {
            detail: detail_snapshot.clone(),
            detail_state: self.detail_state.clone(),
            net: self.diag_net.clone(),
            stats: self.diag_stats.clone(),
            buffered_secs: {
                // 已缓冲位置（秒）＝ **单调缓冲前沿** / 总字节 × 总时长
                //（与 PiliPlus `stream.buffer` 同义）。控制条据此画缓存条。
                let v = &self.diag_net.video;
                let dur = self.play_state.duration;
                let frontier_v = self.max_video_cache_end.get();
                match v.content_length {
                    Some(t) if t > 0 && dur > 0.0 => (frontier_v as f64 / t as f64) * dur,
                    _ => 0.0,
                }
            },
            comments: self.comments.lock().unwrap().clone(),
            comment_total: *self.comment_total.lock().unwrap(),
            comment_loading: self.comment_state.is_loading(),
            comment_sort: self.comment_sort,
            comment_error: self.comment_error.lock().unwrap().clone(),
            thread_open: self.thread_root.clone(),
            thread_replies: self.thread_replies.lock().unwrap().clone(),
            thread_total: *self.thread_total.lock().unwrap(),
            thread_is_end: self.thread_is_end.load(Ordering::Relaxed),
            thread_loading: self.thread_state.is_loading(),
            fav_loading: self.fav_state.is_loading(),
            sb_manual: self.sb_manual.lock().unwrap().clone(),
        };
        // 布局侧统一走 `panel_is_hidden`（= fullscreen || panel_collapsed），而不是
        // 直接读 `fullscreen` —— 拆分「铺满窗口」中间档后，布局关心的是"画面是否
        // 占满可用空间"，与"窗口是否无边框"是两件事。
        // 内容区是否铺满（侧栏/简介收起）——「铺满窗口」与真全屏都成立。
        let fullscreen = self.panel_is_hidden();
        // 是否隐藏窗口 chrome（标题栏/外边距）——**只有真全屏**才成立。
        // 旧实现两者共用一个 bool，导致「铺满窗口」也把标题栏高度置 0：
        // 窗口还有边框，却没有可拖拽/最小化/关闭的标题栏。
        let chrome_hidden = self.fullscreen;
        if data.detail.is_none() {
            // 失败反馈：detail_state 变 Error 即加载失败（bvid 无效/view 接口
            // 报错/12s 超时）。此前仅依赖 detail_error bool，但全工程没有置 true
            // 的路径 → 失败后永远停留黑屏占位，用户看到的是"点开就卡住"而非报错
            // （APP 推荐 bvid 生成算法坏掉时必现）。Error 文案多为友好中文
            // （网络/风控/超时），直接展示；异常路径兜底通用提示。
            let detail_fail_reason = data.detail_state.error().map(|e| e.to_string());
            let body: View = if self.detail_error || detail_fail_reason.is_some() {
                StackPanel::new()
                    .spacing(12.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        text_block("加载失败")
                            .font_size(18.0)
                            .font_weight(FontWeight::BOLD)
                            .foreground(kit::text_primary()),
                        text_block(detail_fail_reason.as_deref().unwrap_or("请检查网络后重试"))
                        .foreground(kit::text_secondary())
                        .text_wrapping(TextWrapping::Wrap),
                        // **必须重新拉 detail**（`ReloadDetail` → `load_detail`），
                        // 不能只"再 open 一次"：签名过期 / CDN 换源 / bvid 无效都要
                        // 靠重拉解决，复用详情里那份旧 URL 只会让用户点多少次失败
                        // 多少次（与 live.rs 的 `Retry` 同款理由）。
                        Button::new()
                            .on_click(cx.message(PlayerMsg::ReloadDetail))
                            .content("重试"),
                    ))
                    .into()
            } else {
                // **加载中必须有可见反馈**：旧实现这里是纯黑 `StackPanel::new().into()`，
                // 用户看到一片黑会以为程序卡死（详情要打一次 view 接口，慢网/
                // 风控下可能十几秒）。改为转圈 + 文案（同 live.rs 的加载态样板），
                // 背景仍是播放器区黑底，版式不变。
                StackPanel::new()
                    .spacing(14.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        ProgressRing::new()
                            .is_active(true)
                            .is_indeterminate(true)
                            .width(32.0)
                            .height(32.0),
                        // 就四个字（用户反馈"网络好还提示网络较慢，很离谱"）。旧文案是
                        // 「正在加载视频信息…」+「网络较慢时可能需要几秒」两行，第二行
                        // **无条件显示**——它把"加载中"说成"你的网不行"，网络正常时纯属
                        // 误导（而且这个面板每次开视频都弹一次，等于每次都先给用户一句
                        // "你网络慢"）。进度环本身已经表达了"在等"，文案只需说清在等什么；
                        // 真要区分慢/正常，应该由**缓冲时长**驱动文案，而不是常驻一句
                        // 免责声明。
                        text_block("正在缓冲")
                            .font_size(14.0)
                            .foreground(kit::text_secondary()),
                    ))
                    .into()
            };
            // 主布局：左列（播放器 STAR + 简介区占位）+ 右列 400 占位，与正常
            // 布局相同的 rows/cols/padding（播放器区高度 = 正常播放页的高度）。
            // 与正常布局取同一套列宽（400 → 440，见下方 `outer_cols` 的注释）
            // 加载态也遵守全屏/铺满：否则真全屏后会留一条 440 宽的空槽，
            // 标题栏也继续占着 TITLEBAR_H。
            let content_full = self.panel_is_hidden();
            let chrome_hidden = self.fullscreen;
            let body_grid = Grid::new()
                .columns([
                    GridLength::Star(1.0),
                    GridLength::Pixel(if content_full { 0.0 } else { 440.0 }),
                ])
                .column_spacing(if content_full { 0.0 } else { 16.0 })
                .children((
                    Grid::new()
                        .rows([
                            GridLength::Star(1.0),
                            GridLength::Pixel(if content_full { 0.0 } else { info_area_h() }),
                        ])
                        .row_spacing(if content_full { 0.0 } else { 12.0 })
                        .children((
                            Border::new()
                                .background(Color {
                                    a: 255,
                                    r: 0x0B,
                                    g: 0x0B,
                                    b: 0x0F,
                                })
                                .horizontal_alignment(HorizontalAlignment::Stretch)
                                .vertical_alignment(VerticalAlignment::Stretch)
                                .content(body),
                            // 简介区占位（信息区高度，透明）
                            Border::new().content(StackPanel::new()),
                        )),
                    // 右列占位（400，透明）
                    Border::new().content(StackPanel::new()),
                ));
            // Grid 无 padding → 套 Border 提供内边距
            let body_element: View = Border::new()
                .padding(Thickness::new(
                    if content_full { 0.0 } else { 16.0 },
                    if chrome_hidden {
                        0.0
                    } else {
                        TITLEBAR_H + if content_full { 0.0 } else { 16.0 }
                    },
                    if content_full { 0.0 } else { 16.0 },
                    if content_full { 0.0 } else { 16.0 },
                ))
                .content(body_grid).into();
            // 叠加 WinUI 标题栏（不占布局行，同正常布局）
            return self.root_stack(
                body_element,
                TitleBar::new()
                    .title("Bili-rs 播放")
                    .vertical_alignment(VerticalAlignment::Top)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .height(if chrome_hidden { 0.0 } else { TITLEBAR_H }),
                cx,
            );
        }

        // detail 已就绪：旧实现持锁借用整个渲染过程，新版把持锁范围压到"取快照"
        // 这一步（见上方 `detail_snapshot`），渲染期零锁——后台线程写回不再被渲染
        // 阻塞，也不会出现"渲染期 detail.lock() 重入自死锁"。
        // 这里只是把同一份 Arc 快照取出来（O(1)），供下方标题栏等少数几处直读；
        // `data.detail` 与它共享同一份模型（下面 `detail_data.字段` 经 Deref 直读，
        // `&detail_data` 也能直接传给要 `&VideoDetailModel` 的函数）。
        let detail_data: Arc<VideoDetailModel> = detail_snapshot.expect("checked");

        // 诊断浮层总开关（`prefs::appearance::debug_overlay`，默认关）。
        //
        // 它只决定**画不画**，不决定**采不采集**：`fps_tick` 的每秒采样与
        // 500ms 轮询的流诊断快照照常跑，所以开关一打开就是当前读数，不必等
        // 采集重新热起来。每帧读一次全局值（`Appearance` 是 `Copy`，代价是
        // 一次锁 + 拷贝），与 `app.rs` 里读 `content_should_be_transparent()`
        // 同款——设置页改完会 `appearance::set` 广播，本窗口订阅后重绘即生效。
        let debug_overlay = get().debug_overlay;

        // 流诊断小浮窗（叠在视频区左上角）：实时流状态摘要，点击展开大浮窗。
        //
        // 「缓存 %」用**单调缓冲前沿** / content_length（与控制条缓存条同一口径，
        // 见 `advance_cache_frontier`）——不能直接用内核 `cache_end`：它是滑动
        // 窗口前沿，seek 回退时整窗搬家、前沿掉回去，浮窗上就会出现"往回拖进度
        // 条，缓冲也跟着倒退"（用户 2026-09-15 反馈的离谱现象）。用户的心智模型
        // 是"缓冲过就是缓冲过"，所以这里取历史最高；真正"能零等待跳到哪"是窗口，
        // 面板里另立一行（可跳转范围）如实展示。
        // 借用而非 clone：`data.net` 是 `PlayerUiData` 的字段，下面全是只读访问。
        // 原实现 `data.net.clone()` 每次渲染克隆两个 `StreamDiag`（各带
        // `active_host` / `switch_reason` 两个 String）——8 次堆分配 × 每秒
        // 至少 5 拍（500ms 轮询×2 + 1s FPS + 1s SetDiagNet + 1s ControlsTick）。
        let net = &data.net;
        let total_mb = net
            .video
            .content_length
            .map(|b| b as f64 / 1_048_576.0)
            .unwrap_or(0.0);
        let cache_pct = match net.video.content_length {
            Some(t) if t > 0 => (self.max_video_cache_end.get() as f64 / t as f64) * 100.0,
            _ => 0.0,
        };
        // demux 滑动窗口大小（技术细节，辅助判断预取是否健康；**会随 seek 变化**，
        // 这是事实——窗口重建后需要重新预取到新位置附近）
        let cache_window_mb =
            (net.video.cache_end.saturating_sub(net.video.cache_start)) as f64 / 1_048_576.0;
        let speed_mb = net.video.download_speed_bps / 1_048_576.0;
        let audio_mb = if net.audio.active {
            Some((net.audio.cache_end.saturating_sub(net.audio.cache_start)) as f64 / 1_048_576.0)
        } else {
            None
        };
        let has_media = total_mb > 0.0;
        let status = if self.ended {
            "● 结束"
        } else if self.play_state.buffering {
            "● 缓冲"
        } else if self.play_state.is_playing {
            "● 播放"
        } else if self.opened_once.get() {
            "○ 暂停"
        } else {
            "○ 未播放"
        };
        // 多源无缝换 host / 弹幕合并摘要：只在诊断浮层打开时才需要（默认关，
        // 而本函数每秒至少 5 拍）。`diag_summary` 的唯一消费者在 `player_area`
        // 里按 `debug_overlay` 分支；原实现无条件构造这几段 `format!`
        // （`s.brief()` 还要再 `format!` + `human_count` + `placement_report()`
        // 快照），每秒几十次分配算完就扔。开关关闭时整块零分配。
        let diag_summary: String = if !debug_overlay {
            String::new()
        } else {
        // 多源无缝换 host：浮窗实时显示"当前在用第几个源"，换源时随之跳动，
        // 直观确认"一家死自动切下一家"生效。
        let mhost = if net.video.candidate_count > 1 {
            format!(
                " · 源{}/{}",
                net.video.active_idx + 1,
                net.video.candidate_count
            )
        } else {
            String::new()
        };
        // 弹幕合并摘要（小浮窗也带一段）：不展开大浮窗就能看到合并有没有生效。
        // 还没有统计（弹幕未拉到）时不追加，免得摘要在最左侧就挂一个空段。
        let dm_brief = self
            .danmaku_merge_stats
            .as_ref()
            .map(|s| format!(" · 弹幕 {}", s.brief()))
            .unwrap_or_default();
        if has_media {
            // 冻结时**不显示 `缓存 0.0%`** —— 小浮窗是常驻可见的那一行，写死 0.0
            // 会被读成"缓冲一直是零"。`缓存?` 一眼就知道"这个数现在拿不到"。
            // 同一行的「窗 X MB」是**当前窗口**口径（不需要单调保护），所以
            // 多实例时它照样是真的，不受冻结影响。
            let cache_seg = if self.frontier_frozen.get() {
                // 用**窗口**口径给个数，而不是 `缓存?` —— 「窗 X MB」下一行的
                // 「窗{cache_window_mb}」与这里同源，都是真实可跳转范围的大小。
                // 小浮窗是常驻可见的一行，只写"?"等于什么都不给。
                format!(
                    "缓存?（窗 {:.1}%） ",
                    net.video.content_length
                        .filter(|t| *t > 0)
                        .map(|t| (cache_window_mb * 1_048_576.0 / t as f64) * 100.0)
                        .unwrap_or(0.0)
                )
            } else {
                format!("缓存 {cache_pct:.1}% ")
            };
            match audio_mb {
                Some(am) => format!(
                    "{status} · {cache_seg}· 窗{cache_window_mb:.1}MB{mhost} · 音频 {am:.1}MB · {speed_mb:.1}MB/s · {n}段{dm_brief}",
                    n = net.video.prefetch_in_flight
                ),
                None => format!(
                    "{status} · {cache_seg}· 窗{cache_window_mb:.1}MB{mhost} · {speed_mb:.1}MB/s · {n}段{dm_brief}",
                    n = net.video.prefetch_in_flight
                ),
            }
        } else {
            format!("{status} · 未播放{dm_brief}")
        }
        };
        // 流诊断小浮窗（点击展开大浮窗）：作为叠加层叠在视频区**左上角**。
        // 摘要文本由 `render_body` 算好传进来（它已经算过 net/cache 等指标，
        // 不重复计算）；点击走 `PlayerMsg::SetDiagOpen`。旧实现是
        // `diag_float: Button` 参数传入后叠放，新版参数改成摘要字符串。

        // 布局：左列（播放器/简介）+ 右列（相关视频/评论 tab 切换）。
        // 左列是 grid：播放器 Star 行（占满剩余高度）+ 简介 Auto 行（固定在下）。
        //   不能用 vstack——StackPanel 主轴不拉伸子元素，播放后 surface 的 desired
        //   高度塌缩为 0（SwapChainPanel 无内容），视频区会消失、控制栏上移。
        // 右列 400 宽固定，tab 内容（相关视频/评论）填满右列剩余高度。
        // 全屏：保持元素树结构不变（SwapChainPanel 不能重建——面板句柄挂载幂等，
        // 新面板无画面会黑屏），只把简介/侧栏的行列尺寸缩到 0，视频占满。
        // 外层 body 是单行 grid（无 rows）；顶部预留标题栏高度走 padding-top
        //（标题栏是叠加层、不参与布局，见 TITLEBAR_H 注释）。
        let (outer_cols, inner_rows) = if fullscreen {
            (
                [GridLength::Star(1.0), GridLength::Pixel(0.0)],
                [GridLength::Star(1.0), GridLength::Pixel(0.0)],
            )
        } else {
            (
                // 右列 **440**（2026-09-28 由 400 加宽，用户反馈"评论太长显得挤"）。
                //
                // 逐层扣完的正文可用宽，与 `COMMENT_BODY_WIDTH` 的口径同源：
                //   440 面板 − 外层 padding 12×2 = 416
                //        − 滚动条让位 16          = 400
                //        − 卡片 padding 12×2      = 376
                //        − 头像 36 + 列间距 10    = **330 DIP 正文宽**
                // 默认字号（14px）下一行 23 个全角字 / 46 个 ASCII 字符，由
                // `comment_text_columns()` 从 330 与**当前字号**现算（历史上这里是
                // 写死的 48：那个常量当初按更宽的栏算，栏宽回落到 400 之后没跟着降，
                // 于是预折行点比真实边界晚 7 列；后来又按 ASCII 宽标定，一行多算
                // 半字，真实放不下 → 行尾孤字。两次都是"常量与栏宽/字号脱钩"）。
                //
                // 代价：视频区 STAR 从 704 收窄到 664（16:9 画面高度随之从 396 降到
                // 373）。视频本身是 letterbox 居中的，两侧本就有黑边，实测无损失。
                [GridLength::Star(1.0), GridLength::Pixel(440.0)],
                // 信息区固定高度（`info_area_h()`）：收藏/分享浮窗作为溢出层显示在
                // 上方视频区，不撑大此行 → 打开浮窗时播放器 STAR 行稳定。
                [GridLength::Star(1.0), GridLength::Pixel(info_area_h())],
            )
        };
        // info_section 返回 (操作栏, 浮窗层)。浮窗层放左列 grid 顶层（grid_row_span 2），
        // 覆盖视频+操作栏：遮罩点击关闭、浮窗锚定按钮上方（可用空间是整个左列）。
        // 两者都是 `View`（`View` 上没有 `grid_row` / `grid_column`）→ 用
        // `positioned` 套一层单格 Grid 承载定位。
        // `info_section` 现在只返回操作栏一层：收藏面板与分享面板都改用了挂在
        // 各自按钮上的原生 `Flyout`（按真实控件几何定位），不再需要手搓的
        // "浮窗层"（遮罩 + 估算锚点的 margin 定位），那层已整体删除。
        let action_bar = positioned(self.info_section(cx, &data), 1, None, None, None);
        // 窗口 WinUI 标题栏：**不在 body 里**（参与布局会破坏 STAR 行高度），
        // 作为独立叠加层放在 root 顶部（见下方 root grid + TITLEBAR_H 注释）。
        // host 检测到 TitleBar widget 自动 SetExtendsContentIntoTitleBar + SetTitleBar，
        // 替换 Windows 原生标题栏；左上角显示视频标题，超长用感叹号省略。
        let body = Grid::new()
            .columns(outer_cols)
            .column_spacing(16.0)
            .children((
                Grid::new().rows(inner_rows).row_spacing(12.0).children((
                        positioned(
                        // 直接 move：`diag_summary` 在本函数里此后不再被读（唯一的消费者就是
                        // `player_area` 的这个形参）。旧实现多留一份 `String`
                        // 深拷贝，纯属每次渲染一次无谓分配。
                        self.player_area(cx, &data, diag_summary, debug_overlay),
                            0,
                            None,
                            None,
                            None,
                        ),
                        action_bar,
                    )),
                positioned(self.side_panel(cx, &data), 0, None, Some(1), None),
            ));
        // 全屏去边距；非全屏顶部多留 TITLEBAR_H 给叠加标题栏（内容不被它盖住）。
        // Grid 无 padding → 套 Border。
        let body_element: View = Border::new()
            .padding(Thickness::new(
                if fullscreen { 0.0 } else { 16.0 },
                if chrome_hidden {
                    0.0
                } else {
                    TITLEBAR_H + if fullscreen { 0.0 } else { 16.0 }
                },
                if fullscreen { 0.0 } else { 16.0 },
                if fullscreen { 0.0 } else { 16.0 },
            ))
            .content(body).into();

        // FPS 面板（右上角叠加，与诊断小浮窗一起挂在窗口右上角）
        // 避开叠加标题栏（extends content 后内容到窗口顶，原 margin 8 会与
        // 最小化/最大化按钮重叠）；全屏无标题栏恢复 8。
        //
        // 受「显示性能诊断浮层」门控（默认关）：关闭时这里只剩一个**没有背景的
        // 外层定位 Border**（画不出任何东西），读数 `self.fps_text` 仍在每秒刷新
        // ——开着开关随时能看到当前值，不必等采集重新热起来。
        //
        // 为什么拆两层：外层负责定位（对齐 + margin），元素类型恒定；内层负责
        // 视觉（背景 / 圆角 / 内边距），在"整块角标"与 `StackPanel::new().into()` 之间切换。
        // 元素在 Empty 与控件之间切换会触发 reactor 的 mirror 跟踪 bug（见
        // `player_area` 的文档注释）。内层必须整块跟着门控走：只把文字换成
        // empty 的话，那层半透明黑底会自己留在画面上。
        let fps_readout: View = if debug_overlay {
            Border::new()
                // ⚠️ 底**必须不透明**（a: 255，不是原来的 140）。
                //
                // 这个角标叠在**视频画面**上，而画面的明暗由内容决定：140 的半透明
                // 黑底叠在白画面上会变成「浅灰底」，而上面的字是白色 —— 白字画浅灰底，
                // 几乎读不出来。用户实测「白色背景下字体和图标看不清」，指的就是这处。
                //
                // 不透明深底 + 白字与画面明暗**无关**：白画面上是深底白字，黑画面上
                // 仍是深底白字，两种情况都读得出。这是「叠在画面上的浮层」该有的样子，
                // 与诊断浮层那类「叠在 app 界面上、必须跟随主题」的浮层性质不同
                // （后者见 `diagnostic_panel` 用 `kit::card_bg()`）。
                .background(Color {
                    a: 255,
                    r: 0x10,
                    g: 0x10,
                    b: 0x14,
                })
                .corner_radius(4.0)
                .padding(Thickness::uniform(6.0))
                .content(
                    text_block(&self.fps_text)
                        .font_size(11.0)
                        .foreground(Color {
                            a: 230,
                            r: 0xFF,
                            g: 0xFF,
                            b: 0xFF,
                        }),
                )
                .into()
        } else {
            StackPanel::new().into()
        };
        let corner: View = Border::new()
            .margin(Thickness::new(
                8.0,
                if chrome_hidden { 8.0 } else { TITLEBAR_H + 8.0 },
                8.0,
                8.0,
            ))
            .horizontal_alignment(HorizontalAlignment::Right)
            .vertical_alignment(VerticalAlignment::Top)
            .content(fps_readout)
            .into();

        // 流诊断大浮窗（点击小浮窗展开）：覆盖播放区中央，显示完整流状态。
        // 外层固定 border（内容 Empty ↔ 面板），避免 overlay 结构切换触发 mirror bug。
        //
        // 与门控同源：`diag_open` 只在小浮窗点击时才置 true，而小浮窗本身受
        // `debug_overlay` 门控——所以关掉开关就等于"大浮窗也关"，即使它此前
        // 被点开过（用户关的是"诊断浮层"这整块，不该留一个孤儿浮窗）。
        // `SetDiagOpen` 的消息链路保持不变：开关打开后，小浮窗仍是大浮窗的入口。
        // ⚠️ 外层的底**必须在这里**，而且必须带圆角（2026-10-17 两轮修正的结论）：
        //
        // 1. 底不能删：内层的 `kit::card_bg()` 本身偏透（它是给"卡片"设计的），
        //    只留它的话整块面板接近全透明，叠在视频上完全看不清（用户实测：
        //    "没有背景了，但是它全透明了"）。
        // 2. 底不能"方角地画"：外层原来是**无圆角**的深色矩形，而内层面板是 12px
        //    圆角 —— 四角于是露出外层的直角，看起来像"圆角上多画了两个尖角"。
        //
        // 所以：`corner_radius` 与内层同值（`DIAG_PANEL_RADIUS`），底也留在这里。
        // 取 `a: 220`（≈86% 不透明）：黑底白字/白底深字都读得清，又保留一点通透感。
        let diag_overlay = Border::new()
            .background(Color {
                a: 220,
                r: 0x10,
                g: 0x12,
                b: 0x16,
            })
            .corner_radius(DIAG_PANEL_RADIUS)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .content(if debug_overlay && self.diag_open {
                self.diagnostic_panel(cx, &data)
            } else {
                StackPanel::new().into()
            });
        // 空降助手 Toast（顶部中央，3 秒自动消失）+ 手动跳过按钮（右下角）
        let sb_toast_el: View = match &self.sb_toast {
            Some((text, at)) if at.elapsed() < Duration::from_secs(3) => Border::new()
                .background(Color {
                    a: 200,
                    r: 0x10,
                    g: 0x12,
                    b: 0x16,
                })
                .border_brush(kit::accent())
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(6.0)
                .padding(Thickness::new(14.0, 8.0, 14.0, 8.0))
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Top)
                .margin(Thickness::new(
                    8.0,
                    if chrome_hidden { 12.0 } else { TITLEBAR_H + 12.0 },
                    8.0,
                    8.0,
                ))
                .content(text_block(text).font_size(13.0).foreground(Color {
                            a: 255,
                            r: 0xFF,
                            g: 0xFF,
                            b: 0xFF,
                }))
                .into(),
            _ => StackPanel::new().into(),
        };
        // 手动跳过按钮：当前位置处于"手动跳过"类别片段内时显示。
        // 渲染快照已由 PlayerUiData 取出（不 clone 整个 Option）。
        let sb_manual_el: View = match &data.sb_manual {
            Some((uuid, _start, end, label)) => {
                // end 是借用字段，先拷贝成值：回调闭包要求 'static
                let end = *end;
                // 手动跳过：直接把目标时刻交给 seek（旧实现是渲染期闭包内
                // `p.seek(end)`；新版渲染期不持有 Player 借用，改为排队
                // `PlayerMsg::SbSkipManual`，由 `update` 在 UI 线程调 `p.seek`）。
                let _ = uuid;
                Border::new()
                    .background(Color {
                        a: 210,
                        r: 0x10,
                        g: 0x12,
                        b: 0x16,
                    })
                    .border_brush(kit::accent())
                    .border_thickness(Thickness::uniform(1.0))
                    .corner_radius(8.0)
                    .padding(Thickness::new(12.0, 8.0, 12.0, 8.0))
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .vertical_alignment(VerticalAlignment::Bottom)
                    .margin(Thickness::uniform(12.0))
                    .content(
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(10.0)
                            .children((
                                text_block(format!("正在播放 {label}"))
                                    .font_size(12.0)
                                    .foreground(Color {
                                        a: 230,
                                        r: 0xFF,
                                        g: 0xFF,
                                        b: 0xFF,
                                    }),
                                Button::new()
                                    .on_click(cx.callback(move |_| {
                                        PlayerMsg::SbSkipManual((end * 1000.0) as u32)
                                    }))
                                    .content("跳过 ›"),
                            )),
                    )
                    .into()
            }
            None => StackPanel::new().into(),
        };

        // ===== 键盘快捷键（挂播放窗口根元素，窗口聚焦即全局生效）=====
        // 状态经 500ms 播放轮询自动同步到 UI，回调只排队消息（回调里改状态
        // 只会改到闭包捕获的快照，必须走 update）。
        // ⚠️ 能力缺口：新版 `AcceleratorKey` 只暴露 Add/Decimal/Divide/Down/
        // Enter/Left/Multiply/N/NumberPad0-9/P/R/Right/Space/Subtract/Up
        // （见 public-api.txt），**没有 F / M / Escape**。因此原来的
        // F（全屏切换）、ESC（退出全屏）、M（静音）三个快捷键在本版无法注册。
        // 全屏仍可用控制条按钮完成；**静音没有替代按钮**——它随 `ToggleMute`
        // 消息一起在本次清理中删除了（该消息从未被构造过），要静音请用控制条的
        // 音量滑块拉到 0（或按 ↓ 把音量减到底）。
        // 音量快捷键的步进目标**不在渲染期算**：`cx.callback` 的映射闭包要求
        // `'static`（捕获不了 `&self`），而加速键只在重渲染时重建——把
        // `volume ± 0.1` 算好 move 进闭包，同一渲染帧内连按两下发出的都是同一个
        // 目标值（第二下等于没按）。改为排 `AdjustVolume(增量)`，由 `update`
        // 读内核当前音量后叠加。
        let accelerators = KeyAccelerators::new([
            // 空格：播放/暂停（未 open 过则走完整 open 流程）
            KeyAccelerator::new(
                AcceleratorKey::Space,
                AcceleratorModifiers::None,
                cx.message(PlayerMsg::TogglePlay),
            ),
            // ← / →：±5s（旧实现直接操作 Player，新版排队 PlayerMsg::SeekBy）
            KeyAccelerator::new(
                AcceleratorKey::Left,
                AcceleratorModifiers::None,
                cx.callback(|_: ()| PlayerMsg::SeekBy(-5.0)),
            ),
            KeyAccelerator::new(
                AcceleratorKey::Right,
                AcceleratorModifiers::None,
                cx.callback(|_: ()| PlayerMsg::SeekBy(5.0)),
            ),
            // ↑ / ↓：音量（增量语义，见上方注释）
            KeyAccelerator::new(
                AcceleratorKey::Up,
                AcceleratorModifiers::None,
                cx.callback(|_: ()| PlayerMsg::AdjustVolume(0.1)),
            ),
            KeyAccelerator::new(
                AcceleratorKey::Down,
                AcceleratorModifiers::None,
                cx.callback(|_: ()| PlayerMsg::AdjustVolume(-0.1)),
            ),
        ]);

        Grid::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .key_accelerators(accelerators)
            .children((
                body_element,
                // WinUI 标题栏叠加层：Top 对齐 + 固定高度，**不占布局行**（TitleBar 参与
                // grid 行布局会让 STAR 行退化为内容高度，见 TITLEBAR_H 注释）。全屏隐藏。
                TitleBar::new()
                    .title(title_bar_text(&detail_data.title))
                    .vertical_alignment(VerticalAlignment::Top)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .height(if chrome_hidden { 0.0 } else { TITLEBAR_H }),
                corner,
                sb_toast_el,
                sb_manual_el,
                diag_overlay,
                // ⚠️ **图片全屏查看器必须挂在这里**（用户反馈"评论图片点都点不动"）。
                // 它曾经**只**挂在 `render_body` 早退（detail 未就绪）那条分支的
                // `root_stack` 上，正常播放页这个根 Grid 少了它 —— 于是点评论附图
                // 时 `OpenImage` 确实把 `image_viewer` 置上了、也确实重渲染了，
                // 屏幕上却什么都不出现：状态改了但没有层去画它，表现就是"点了
                // 没反应"。两处根 Grid 现在都挂同一个 `image_viewer_layer`，
                // 少一条分支就少一处将来漏改的地方（这正是 `root_stack` 存在的
                // 理由，见其文档注释）。
                //
                // 顺序即叠放次序：必须**最后**，否则会被标题栏/正文/诊断浮窗压住。
                self.image_viewer_layer(cx),
            ))
            .into()
    }
}
/// 写时复制地修改详情模型（自由函数版：后台线程的切档/换源/自愈重拉闭包用，
/// 它们拿不到 `&PlayerWindow`）。返回 `false` = 当前没有详情（未加载/已切走），
/// 什么都没做。语义与 [`PlayerWindow::update_detail`] 完全一致。
fn update_detail_slot(
    slot: &Mutex<Option<Arc<VideoDetailModel>>>,
    f: impl FnOnce(&mut VideoDetailModel),
) -> bool {
    let mut guard = slot.lock().unwrap();
    let Some(cur) = guard.as_ref() else {
        return false;
    };
    let mut next = (**cur).clone();
    f(&mut next);
    *guard = Some(Arc::new(next));
    true
}

// ===================== 诊断面板 =====================

/// 指针移动回调（视频区 / 控制条共用）：**不排队消息**的节流版
/// `ControlsActivity`。
///
/// 语义与旧版（每次移动都排队 `ControlsActivity`）保持一致的三件事：
/// 1. 刷新 `controls_last_active_at`（3s 静止自动隐藏的锚点）——这里直接写，
///    与 `update` 里那份写的是同一个 `Cell`；
/// 2. 若控制条当前隐藏 → 排队一次 `ControlsActivity` 把它唤出来
///   （`update` 会置可见并重新起 `arm_controls` 的 1s 自唤醒链）；
/// 3. 若已可见 → 只刷新时间戳，**不**触发整窗重渲染（旧版这才是主要开销）。
///
/// 节流窗口 120ms：事件频率再高也最多 ~8 次/s 唤醒（远低于每帧数十次），
/// 而自动隐藏判定的时间精度只需 <3s，120ms 的粒度完全够。
fn controls_pointer_moved(
    sender: LocalSender<PlayerMsg>,
    ping_at: Rc<Cell<u64>>,
    visible: Rc<Cell<bool>>,
    last_active: Cell<u64>,
) -> Callback<PointerEventInfo> {
    /// 指针活动节流窗口（ms）。
    const POINTER_PING_THROTTLE_MS: u64 = 120;
    Callback::new(move |_info: PointerEventInfo| {
        // **单调钟**（`policy_now_ms`）：节流是"过去了多久"的测量，墙钟被
        // 回拨/校时会让差值饱和成 0 → 永久落在节流窗口内 → 指针再也唤不醒
        // 控制条（本项目对间隔测量的既有约定，见 `controls_last_active_at`）。
        let now = policy_now_ms();
        // 时间戳刷新同样受限：3s 静止判定不需要 120ms 以内的精度，而每次事件
        // 都写一次 Cell 在数百 Hz 的指针事件下并不免费。
        if now.saturating_sub(ping_at.get()) < POINTER_PING_THROTTLE_MS {
            return;
        }
        ping_at.set(now);
        last_active.set(now);
        if visible.get() {
            return; // 已可见：没有任何需要重渲染的变化
        }
        let _ = sender.send(PlayerMsg::ControlsActivity);
    })
}

/// 诊断面板一行（标签左、值右，值超宽按 `Wrap` 折行）。
///
/// **两列 Grid + `Wrap`** 是排版约束，**不是**裁切的解药：`Wrap` 只在**排布约束**
/// 有限时才会折行，而 `Wrap` 只在"折行后的最终宽度"上生效——两者必须一致。
/// 本面板把一致性做在**内容根**上：滚动区内容根是 `Border::width(content_w)`
/// （见 `diagnostic_panel`），于是每一行的可用宽度都是确定值 `content_w`，
/// 标签列取确定的 `DIAG_LABEL_W`，值列 `Star` 解析出的剩余宽也就是确定值
/// （`content_w − DIAG_LABEL_W − DIAG_LABEL_GAP`）。**没有"解析值恰好落在文本
/// 自然宽度附近"这种情形**，因此不会出现"文本按更宽的约束排好行、再按更窄的最终
/// 宽度被裁掉尾部"。
///
/// 这条约束不是凭空的。真机截图（150% 缩放，像素级测量）：`tick 分解` 一行的值被硬切
/// ——文字 ink 止于 584 px，**下一个亮像素是 630 px 的视频画面**，中间没有第二行；
/// 裁剪边界距内容区右缘 15 DIP（≈ 覆盖式滚动条展开时的宽度）。而同一行的 `Star`
/// 列实测**有界**（330 DIP = 内容列 388 − 标签 49 − 间距 8，用 `Slider::on_size_changed`
/// 读出的真实布局宽），同一串文本在 314/300/224 DIP 的列里又确实折成两行。三条放在
/// 一起：**行宽不是"无限大"，而是"最终生效的宽度比排版时用的宽度窄"**——外层按更宽的
/// 约束把文本排成一行，再按更窄的最终宽度把溢出部分裁掉。把宽度**显式钉死**
/// （内容根定宽 + 标签列定宽 + 值列因此确定）就是针对这条：排布约束 == 最终宽度，
/// 没有任何"解析值恰好落在文本自然宽度附近"的窗口期。
///
/// 标签列用**固定宽度**（`DIAG_LABEL_W`）而不是 `Auto`：全表标签列等宽 → 各行的
/// 数值起点一致，整块面板成为一张可逐列扫读的表。
fn diag_row(label: &str, value: String) -> View {
    Grid::new()
        .columns([GridLength::Auto, GridLength::Star(1.0)])
        .column_spacing(DIAG_LABEL_GAP)
        .children((
            text_block(label)
                .font_size(13.0)
                .foreground(kit::text_secondary())
                // 标签过长时折行（而不是挤压/溢出值列）；正常标签（≤118 DIP）只有一行
                .text_wrapping(TextWrapping::Wrap)
                .width(DIAG_LABEL_W)
                .grid_column(0),
            text_block(value)
                .font_size(13.0)
                .foreground(kit::text_primary())
                .text_wrapping(TextWrapping::Wrap)
                .grid_column(1),
        ))
        .into()
}

/// 数值表行：标签 + 若干「名称 / 数值（右对齐、等宽数字）」列。
///
/// 为什么不让一行塞一个长串（`tick 0.38 · 泵v 0.00 · 弹幕 0.01 · …`）：
/// 1. **逐列可比**：同一位置的数字在不同秒之间上下对齐，读者做的是"扫一列"，
///    而不是"在一串里找第几个数"；
/// 2. **列内右对齐 + 等宽字体（Consolas）**：数字宽度随位数变化（`9.99` → `10.00`），
///    右对齐把变化吸收在列内，行内其它列纹丝不动；等宽数字让小数点也站在同一竖线上；
/// 3. **名称在数值上方**：列是自解释的，不必靠位置记忆（也不损失任何一项数据）。
///
/// **整块紧跟标签列（`Left`），不贴面板右缘**：数值与它的标签必须读作同一行——
/// 把整块推到右边缘会在标签和数值之间留下上百 DIP 的空档，眼睛要横跨空白去找
/// "这行到底是什么数"，反而更差；留白应该留在**行尾**（右侧），而不是夹在标签与
/// 数值中间。列内仍然是右对齐的（第 2 条），所以"数字对齐"这件事一点没丢。
fn diag_metric_row(label: &str, cells: Vec<(String, &'static str)>) -> View {
    Grid::new()
        .columns([GridLength::Auto, GridLength::Star(1.0)])
        .column_spacing(DIAG_LABEL_GAP)
        .children((
            text_block(label)
                .font_size(13.0)
                .foreground(kit::text_secondary())
                .text_wrapping(TextWrapping::Wrap)
                .width(DIAG_LABEL_W)
                .grid_column(0),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(DIAG_NUM_GAP)
                .horizontal_alignment(HorizontalAlignment::Left)
                .grid_column(1)
                .keyed_children(cells.into_iter().enumerate().map(|(index, (value, unit))| {
                            KeyedView::new(index as u64, diag_metric_cell(value, unit))
                })),
        ))
        .into()
}

/// 数值表里的一列：名称（小号、次级色）+ 数值（右对齐、等宽字体）+ 单位。
///
/// 宽度全部**显式**给出（`DIAG_NUM_W`）：横向 `StackPanel` 给子元素的是无限宽，
/// 但这一列里每个元素都自带确定宽度，所以既不需要父级约束、也不会因内容变化而抖动。
fn diag_metric_cell(value: String, unit: &'static str) -> View {
    StackPanel::new()
        .spacing(2.0)
        .children((
            // 两处都用 `text_block_monospace` 而不是 `kit::text_block`：这是全站唯一
            // 有意**不**套用户字体的地方 —— 诊断数字要按位对齐（`DIAG_NUM_FONT` 等宽），
            // 单位列也要与数字列同族才好读。换字体后这两行不变，正是意图。
            kit::text_block_monospace(unit)
                .font_size(10.5)
                .foreground(kit::text_secondary())
                .width(DIAG_NUM_W)
                .horizontal_alignment(HorizontalAlignment::Left),
            // 数值框定宽 + 右对齐（TextBlock 没有 TextAlignment 槽，用"定宽容器 +
            // 右对齐子元素"等价实现：子元素按期望宽贴右缘，数字右端即对齐）。
            Border::new().width(DIAG_NUM_W).content(
                kit::text_block_monospace(value)
                    .font_size(13.0)
                    .font_family(DIAG_NUM_FONT)
                    .foreground(kit::text_primary())
                    .horizontal_alignment(HorizontalAlignment::Right),
            ),
        ))
        .into()
}

/// 面板分组标题：强调色标题 + 一条极淡的分隔线，把 ~20 行分成可扫读的段。
///
/// 上边距 8：与面板内容区 6 DIP 的行距合起来，**组间 14 / 组内 6**——两个数字
/// 全程不变（同一份常量），所以"分组之间留白一致"是结构保证，不是手感。
fn diag_section(title: &str) -> View {
    let heading: View = text_block(title)
        .font_size(12.5)
        .font_weight(FontWeight::SEMI_BOLD)
        .foreground(kit::accent())
        .into();
    let divider: View = Border::new()
        .height(1.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .background(Color {
            a: DIAG_DIVIDER_ALPHA,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        })
        .into();
    StackPanel::new()
        .spacing(6.0)
        .margin(Thickness::new(0.0, DIAG_SECTION_GAP, 0.0, 0.0))
        .children((heading, divider))
        .into()
}

// ── 数值格文本（纯函数，可单测）────────────────────────────────────────
//
// 为什么抽出来：这几格的**边界**（没有采样 / 帧统计不可用）比正常路径更容易
// 出错，而它们的错误形态都是"显示了一个看起来完全合理的数字"——在面板上与
// 真值无法区分。抽成纯函数后，这两条边界由 `diag_metric_text_tests` 钉住。

/// 没有采样时的占位文本（与面板其它行同一个字面量，避免"有的行写 `—`、有的
/// 行写 `暂无`"）。
const DIAG_NO_SAMPLE: &str = "—";

/// `GetFrameStatistics` 不可用时的占位文本。
///
/// 不可用时内核**不再更新**这三格（保持上一次读数），所以**不能显示数字**：
/// 那会让"上一次的 120Hz"冒充"现在跑在 120Hz"，而这几格存在的意义恰恰就是
/// 分辨"现在几 Hz"。
const DIAG_FRAME_STATS_UNAVAILABLE: &str = "(不可用)";

/// 毫秒文本：两位小数（`0.41` / `14.55`）；≥ 1000ms 收成整数。
///
/// 52 DIP 的数值列只放得下约 6 个 Consolas 字符：`1000.00`（7 字符）会被裁掉
/// 尾数，而**被裁掉的数字看着仍像一个真数字**。1000ms 以上的单次 present 判读
/// 只需要量级（"UI 线程被卡住了"），整数够用。
fn ms_text(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{ms:.0}")
    } else {
        format!("{ms:.2}")
    }
}

/// 计数值文本：≤ 999999 原样（`117` / `216000`）；更大时缩写成 `1.7M` / `999M`。
///
/// 这些计数都是**累计值**（进程启动至今），长会话必然越过 6 位 —— 52 DIP 的列
/// 放不下就会裁掉末位，**被裁掉的数字看着仍像一个真数字**。判读关心的是量级与
/// 增长（"这一秒涨了多少"），缩写不影响结论。
fn count_text(n: u64) -> String {
    if n < 1_000_000 {
        return n.to_string();
    }
    let (value, suffix) = if n < 1_000_000_000 {
        (n as f64 / 1_000_000.0, "M")
    } else if n < 1_000_000_000_000 {
        (n as f64 / 1_000_000_000.0, "G")
    } else {
        (n as f64 / 1_000_000_000_000.0, "T")
    };
    if value < 100.0 {
        format!("{value:.1}{suffix}")
    } else {
        format!("{value:.0}{suffix}")
    }
}

/// `Present1` **均值**（毫秒）= 累计耗时 ÷ 累计次数。
///
/// `calls == 0` → [`DIAG_NO_SAMPLE`]，**绝不能给 `0.00`**：`present` 计数只在
/// 真的发生 `Present1` 时增长，暂停/未上屏时会读到 0 次；此时 `0.00ms` 会被
/// 读成"present 快到不花时间"，与事实相反（**没有调用 ≠ 调用很快**）。
fn present_mean_ms_text(calls: u64, total: Duration) -> String {
    if calls == 0 {
        return DIAG_NO_SAMPLE.to_string();
    }
    ms_text(total.as_secs_f64() * 1000.0 / calls as f64)
}

/// 单次 `Present1` **最长**耗时（毫秒，两位小数）。无采样时同
/// [`present_mean_ms_text`]：一次调用都没有，就没有"最长的一次"。
fn present_max_ms_text(calls: u64, max: Duration) -> String {
    if calls == 0 {
        return DIAG_NO_SAMPLE.to_string();
    }
    ms_text(max.as_secs_f64() * 1000.0)
}

/// 显示器 vblank 速率（**毫赫兹** ÷ 1000 → Hz，一位小数）。
///
/// 一位小数是有意的：数值列宽 52 DIP（`DIAG_NUM_W`）只放得下约 6 个 Consolas
/// 字符，`120.000`（7 字符）会被裁掉尾数——**被裁掉的数字比少一位小数的数字
/// 危险得多**（前者看着仍像一个真数字）。而这一格的判读只有两档：≈120（正常）
/// 与 ≈60（面板/系统切到了 60Hz，实测得出），一位小数够分。
fn refresh_hz_text(milli_hz: u32) -> String {
    format!("{:.1}", milli_hz as f64 / 1000.0)
}

/// 每 vblank 的帧数（**千分比** ÷ 1000，三位小数：`1.000` / `0.500`）。
fn per_refresh_text(milli: u32) -> String {
    format!("{:.3}", milli as f64 / 1000.0)
}

/// 帧统计三格的可用性门禁：不可用 → 占位文本（**而不是数字**）。
fn frame_stats_readout(value: String, available: bool) -> String {
    if available {
        value
    } else {
        DIAG_FRAME_STATS_UNAVAILABLE.to_string()
    }
}

/// 「present 分布」一行的数值格：均值 / 最大 / `>1ms` / `>8ms` / 总次数。
fn present_dist_cells(bd: &TickBreakdown) -> Vec<(String, &'static str)> {
    vec![
        (
            present_mean_ms_text(bd.present_calls, bd.present_total),
            "均值 ms",
        ),
        (
            present_max_ms_text(bd.present_calls, bd.present_max),
            "最大 ms",
        ),
        (count_text(bd.present_over_1ms), ">1ms 次"),
        (count_text(bd.present_over_8ms), ">8ms 次"),
        (count_text(bd.present_calls), "总次数"),
    ]
}

/// 「面板 / 合成」一行的数值格：面板 Hz / 每 vblank 提交 / 每 vblank 上屏。
///
/// 列名用 `提交/vbl`（而不是 `每vblank提交`）：列名框宽同样只有 52 DIP，
/// `vblank` 6 个 ASCII 加 3 个 CJK 会溢出被裁——**列名被裁读者就不知道这一格
/// 是什么**（任务里"数字被裁"的两种形态之一）。
fn panel_sync_cells(bd: &TickBreakdown) -> Vec<(String, &'static str)> {
    vec![
        (
            frame_stats_readout(
                refresh_hz_text(bd.display_refresh_hz_milli),
                bd.frame_stats_available,
            ),
            "面板 Hz",
        ),
        (
            frame_stats_readout(
                per_refresh_text(bd.presents_per_refresh_milli),
                bd.frame_stats_available,
            ),
            "提交/vbl",
        ),
        (
            frame_stats_readout(
                per_refresh_text(bd.shown_frames_per_refresh_milli),
                bd.frame_stats_available,
            ),
            "上屏/vbl",
        ),
    ]
}

/// 叠加上传量的文本：**自适应单位**（`B` / `K` / `M` / `G` / `T`），整串
/// ≤ 6 个字符。
///
/// 为什么不像相邻行那样把单位提到列名上：这一格的量级会跨十几个数量级（静态
/// 字幕期间几 MB；"跳过"失效时按"每帧一个平面"累计，几十分钟就到 TB 级），
/// 固定单位必然在某一段冲出 52 DIP 的列宽 —— 被裁掉的数字看着仍像真数字。
/// 判读只需要量级（"几乎不动" vs "随每帧膨胀"），单位跟着数字走也就不会出现
/// "列名说 MB、数字其实是 GB"这种错配。
fn overlay_upload_amount_text(bytes: u64) -> String {
    const UNITS: [(&str, f64); 5] = [
        ("P", 1024.0 * 1024.0 * 1024.0 * 1024.0 * 1024.0),
        ("T", 1024.0 * 1024.0 * 1024.0 * 1024.0),
        ("G", 1024.0 * 1024.0 * 1024.0),
        ("M", 1024.0 * 1024.0),
        ("K", 1024.0),
    ];
    if bytes == 0 {
        return "0B".to_string();
    }
    let value = bytes as f64;
    for (suffix, scale) in UNITS {
        if value >= scale {
            let v = value / scale;
            return if v < 10.0 {
                format!("{v:.2}{suffix}")
            } else if v < 100.0 {
                format!("{v:.1}{suffix}")
            } else {
                format!("{v:.0}{suffix}")
            };
        }
    }
    format!("{bytes}B")
}

/// 「叠加上传」一行的数值格：上传次数 / 上传量 / 跳过次数。
fn overlay_upload_cells(bd: &TickBreakdown) -> Vec<(String, &'static str)> {
    vec![
        (count_text(bd.overlay_plane_uploads), "上传 次"),
        (
            overlay_upload_amount_text(bd.overlay_plane_upload_bytes),
            "上传量",
        ),
        (count_text(bd.overlay_plane_upload_skips), "跳过 次"),
    ]
}

/// 「最近换源原因」行的**标签**（面板与单测共用一份字面量：单测要能断言
/// "用户看到的正是这一行"，标签散在构造点里就断言不了）。
const SWITCH_REASON_LABEL: &str = "最近换源原因";

/// 「最近换源原因」行的值：**内核原文**（空串 = 本轮还没换过 → `None`，整行不渲染）。
///
/// 为什么不给默认文案：内核侧约定"空串 = 还没换过"，而面板上「本轮换源 0 次」
/// 已经把这件事说清楚了；再补一句"尚未换源/未知"只是噪声，还会让"没换过"与
/// "换过但没记上原因"看起来一样。为什么原样透传：原因文本由内核生成
/// （`erika::source::SourceDiagSnapshot::last_host_switch_reason`，形如
/// `a.bilivideo.com → b.bilivideo.com：starving(前向0.8s<2.0s 持续3.2s)`），
/// 宿主自己再拼一套说法就会出现"内核日志一个原因、面板另一个原因"。
fn switch_reason_text(reason: &str) -> Option<String> {
    let trimmed = reason.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// 字节数 → MB 文本；`None`（总长未知：HEAD 未回/源未就绪）→ "未知"。
///
/// 旧写法一律 `unwrap_or(0)`，于是"文件大小 视频 0.0 + 音频 0.0 MB"、
/// "缓冲前沿 x / 0 MB（0.0%）"在元信息还没拿到时**看着像真的**（用户以为
/// 文件是空的）。诊断面板宁缺勿假：拿不到就写"未知"。
fn mb_text(bytes: Option<u64>) -> String {
    match bytes {
        Some(b) => format!("{:.1}", b as f64 / 1_048_576.0),
        None => "未知".to_string(),
    }
}

/// 连续多少个 poll tick 报同样的时长，才认它是真值（`stable_duration` 的判据）。
///
/// 取 3 = 1.5 秒（poll 是 500ms）。依据是实测里那个错值只存在 **1~2 个 tick**
/// （`dur=232.7` 出现在 tick0/tick1，第三次已经报真值 2015.6）。
///
/// 为什么不能取 1（一有值就用）：起播第一个 tick 的值恰恰就是错的那个 —— 实测
/// `[poll] pos=0.39 dur=232.70` 与 `Ready→Playing` 同一毫秒。
/// 为什么不能取 5+：真实时长是常量，多等 2 秒只会让进度条在开头空着。
const DURATION_STABLE_TICKS: u32 = 3;

impl PlayerWindow {
    /// 推进"已缓冲前沿"的单调峰值（视频 + 音频）。
    ///
    /// **必须单调**（用户反馈"往前拖拽时缓冲也跟着倒退，很离谱"）：内核的
    /// `cache_end` 是**滑动窗口的前沿**——seek 回退会重建窗口（`reset_cache`），
    /// 前沿随之掉回新位置附近；而用户的心智模型是"缓冲过就是缓冲过"。真正
    /// "拖过去零等待"的范围是窗口本身，面板里单列一行（可跳转范围）如实展示，
    /// 这里只保存历史最高，保证进度条上的缓存条与浮窗百分比不会倒退。
    ///
    /// **只在诊断可信时推进**：`diag_net` 来自 Erika 的**进程级** 2 槽，多窗口
    /// 并存时可能是别的流的数字；单调值一旦被别人的 `cache_end` 抬高就
    /// **不可逆**（真实前沿之后追不上，缓冲条会一直虚高）。
    ///
    /// 推进点放在渲染期（每帧读一次快照）：缓冲前沿只在数据到达时前进，正常
    /// 帧率足够采样到每一次前进，又不必给 500ms 轮询再加一次 `network_diag()`。
    ///
    /// 冻结时**不静默 return**：把 [`Self::frontier_frozen`] 置上，让显示层能
    /// 把"不可采信"如实告诉用户。详见该字段的文档（粒度错配导致多开播放器
    /// 就让缓冲%永久显示 0.0%）。
    /// 记下当前流身份；发现**换了流**就归零缓冲前沿并回报 `true`。
    ///
    /// 判据：音频/视频的 `content_length` 变了。对同一条流它是**恒定**的，所以
    /// "变了"唯一可能的解释就是内核那个进程级 2 槽被另一条流接管了。
    ///
    /// # 名字为什么带"记下"
    ///
    /// 它**不是**纯判断函数：跨拍比较总长就必须把这一拍的值存起来。返回 `true`
    /// 时它已经**归零了 `max_*_cache_end`** —— 调用方看到 `true` 就该跳过本拍采信
    /// （那两个 `cache_end` 仍可能属于上一条流）。
    ///
    /// # 为什么不只用"内容自洽"（`cache_end > content_length`）
    ///
    /// 因为两个值是**同一拍**采到的。换流那一瞬它们会**同时**还是旧流的值，
    /// 于是 `cache_end <= content_length` 成立，自洽检查放行 —— 而 `max()` 让
    /// 被放行的旧值**不可逆**。跨拍比较总长才能看出"这一拍的数据不是我的"。
    ///
    /// # 为什么两个流分别记、而不是合成一个信号
    ///
    /// 内核是 2 个独立槽（0=视频 / 1=音频）。DASH 双流占满两个；单流/直播只用槽 0。
    /// 所以"视频总长变了但音频没变"是完全正常的（DASH 视频换源、音频缓存复用），
    /// 合并成一个布尔会把这情况误判成"换流"，从而白白归零缓冲前沿。
    ///
    /// # `0` 的含义
    ///
    /// `0` 表示"服务端没报总长"（`content_length` 为 `None`）。**不参与比较**：
    /// `None → Some` 只是"总长姗姗来迟"，不是换流；而把它当成变化会让刚开流就
    /// 归零一次（无害但无意义），当成不变则会在 `Some → None` 时误判。
    fn note_stream_identity(&self, v_len: u64, a_len: u64) -> bool {
        let prev_v = self.last_video_content_len.swap(v_len, Ordering::Relaxed);
        let prev_a = self.last_audio_content_len.swap(a_len, Ordering::Relaxed);
        let v_changed = prev_v != 0 && v_len != 0 && prev_v != v_len;
        let a_changed = prev_a != 0 && a_len != 0 && prev_a != a_len;
        if v_changed || a_changed {
            // 前沿必须归零：它是"这条流已经下载到过哪里"，换流后旧值只属于上一条流。
            // 不清的话新流一开就显示"已经缓冲到 90%"，而且永远追不回来。
            self.max_video_cache_end.set(0);
            self.max_audio_cache_end.set(0);
            diag(format!(
                "[frontier] 流身份变更（前总长 v={prev_v} a={prev_a} → v={v_len} a={a_len}）\
                 → 前沿归零，并跳过本拍采信（这一拍的值仍可能属于上一条流）"
            ));
            return true;
        }
        false
    }

    /// 推进单调缓冲前沿（见下方各道门控的说明）。
    fn advance_cache_frontier(&self) {
        if !diag_trusted() {
            self.frontier_frozen.set(true);
            return;
        }
        self.frontier_frozen.set(false);
        // ── 跨流残留自检（2026-10-05 补）──
        //
        // `diag_trusted()` 挡不住这一类污染：内核诊断槽是**进程级**的，而
        // `Player::drop` **不清槽**。于是"已关闭窗口"留下的 `cache_end` 会被下一个
        // `Player` 在**自己还没写过槽值**的那几帧里读到 —— 而 `max()` 让这个残留值
        // **不可逆地**被采纳（本实例之后真正的缓冲前沿永远追不上）。
        //
        // 实测症状（用户 2026-10-05 截图）：小浮窗 `播放 · 缓存 226.9%`，
        // `窗口 17.8MB` —— 分子是上一个视频的字节数，分母是本视频的
        // `content_length`，于是百分比 > 100%。用户原话："拖拽就跳回开头"，
        // 因为缓冲条量程本身是错的。
        //
        // 判据取**纯数据自洽**：已下载前缀不可能超过流的总长，所以
        // `cache_end > content_length` 一定不属于当前流。两个值同属一条流时这个
        // 不等式恒成立（`cache_end ≤ content_length`），所以它**不会误伤**合法数据
        // —— 与 `LIVE_PLAYERS` 那种"猜有几条流"的进程级判据不同，这条只看
        // 数据本身讲不讲道理。
        //
        // `content_length` 为 `None` 时**不判**：服务端没报总长，此时无法证伪，
        // 宁可采信（否则缓冲条永远不动）。
        //
        // ── 但自洽检查单独不够（2026-10-05 补）──
        //
        // `cache_end` 与 `content_length` 是**同一拍**采到的。换流那一瞬两者会
        // **同时**还是旧流的值 → `cache_end <= content_length` 成立 → 自洽检查
        // 放行 → 旧流的字节数被当成新流的前沿，而 `max()` 让它**不可逆**。
        //
        // 所以再补一条**跨拍身份信号**：`content_length` 对同一条流是**恒定**的，
        // 它变了就说明内核那个进程级槽被另一条流接管了（换片 / 自愈换源 / 新开窗）。
        // 检测到就归零前沿**并跳过本拍采信**（本拍那两个值仍可能是旧的）。
        //
        // 跳过一跳的代价：缓冲条晚一帧（16ms）起动。漏掉这一拍的代价：量程被
        // 永久抬高，用户看到 `缓存 226.9%` 且拖拽量程是错的。这个交换很划算。
        let v_len = self.diag_net.video.content_length.unwrap_or(0);
        let a_len = self.diag_net.audio.content_length.unwrap_or(0);
        // 宿主明确知道"刚换了视频" → 这一拍的内核槽必然还是上一条流的。
        // 优先于总长信号，因为总长相同的换流它抓不到。
        if self.frontier_settle_next.replace(false) {
            self.max_video_cache_end.set(0);
            self.max_audio_cache_end.set(0);
            self.frontier_stale_logged.store(false, Ordering::Relaxed);
            // **仍然要记录流身份**（拿到的仍是**旧流**的总长，这正是我们要的）。
            //
            // 少了这一句，`last_*_content_len` 会永远是 0 → `note_stream_identity`
            // 的 `prev != 0` 前置条件永不成立 → 那条"总长变了"的信号**一次都不会
            // 触发**。而它恰恰是覆盖"宿主不知道的换流"（自愈换源、多窗抢槽）的唯一
            // 一道。实测症状：换过片却一条 `流身份变更` 都没有。
            let _ = self.note_stream_identity(v_len, a_len);
            return;
        }
        let swapped = self.note_stream_identity(v_len, a_len);
        if swapped {
            // 本拍的 `cache_end` 归属不明，一律不采信
            self.frontier_stale_logged.store(false, Ordering::Relaxed);
            return;
        }
        let v = self.diag_net.video.cache_end;
        let v_stale = v_len > 0 && v > v_len;
        if !v_stale && v > self.max_video_cache_end.get() {
            self.max_video_cache_end.set(v);
        }
        let a = self.diag_net.audio.cache_end;
        let a_stale = a_len > 0 && a > a_len;
        if !a_stale && a > self.max_audio_cache_end.get() {
            self.max_audio_cache_end.set(a);
        }
        if v_stale || a_stale {
            // **每段"污染期"只打一条**：`false` = 还没打点，打完置 `true`；
            // 数据恢复正常后清回 `false`，下次再污染才重新打点。
            // 不这样做的话每 tick（60Hz）一条，几秒就能把日志淹掉 ——
            // 而"偶发但持续"的污染恰恰最需要留证据。
            if !self.frontier_stale_logged.swap(true, Ordering::Relaxed) {
                diag(format!(
                    "[frontier] 拒绝采信跨流残留：v={v}/{v_len:?} a={a}/{a_len:?} \
                     （内核槽进程级，关闭的窗口不留下一个干净的 0；先采信就会不可逆抬高量程）"
                ));
            }
        } else {
            self.frontier_stale_logged.store(false, Ordering::Relaxed);
        }
    }
    /// 把内核报的时长过一遍稳定性判据，返回**可以信任**的时长（秒）。
    ///
    /// 返回 0 表示"还没拿到可信时长"，调用点据此走"时长未知"分支（不画满条、
    /// 不显示总时长），而不是拿错值画一个看着像真的进度条。
    ///
    /// # 为什么要这么绕（实测事故，不是假想）
    ///
    /// 2026-10-04 的日志（同视频 BV1t2Bv6tEf d）：
    /// ```text
    /// [157] Ready→Playing pos=0.39s
    /// [158] [poll] pos=0.39 dur=232.70      ← 错值
    /// [164] [pos] 内核 pos=1.1s dur=232.7s  ← 仍错
    /// ……
    /// [末行] [pos] 内核 pos=290.1s dur=2015.6s  ← 真值
    /// ```
    /// 同一视频的时长在几百毫秒里从 232.7 跳到 2015.6（差 **8.7 倍**）。用户
    /// 看到的是「刚点进来进度条就是满的」+「左边 13:36 右边 3:39 对不上」。
    ///
    /// `232.7` 几乎肯定是**音频流**的时长（DASH 双流时长本该一致，但内核在
    /// 只解到音频那一路时就报了）。这属于内核侧的问题，但宿主不能把一个
    /// "几百毫秒内会变的数"直接当作常量渲染出去 —— 那是用户看得到的错误。
    ///
    /// # 判据为什么是"连续不变"而不是"取最大"
    ///
    /// 取最大值会在**真正更长的视频**上永久卡在短值（进度条永远走不满，且右侧
    /// 总时长一直偏小）。等稳定则对两种情况都对：错值活不过 1.5s，真值一旦出现
    /// 就一直对。
    /// 从详情模型里挑出**当前分P**的时长（秒）。
    ///
    /// # 两级来源，为什么都要
    ///
    /// 1. [`VideoDetailModel::play_duration_secs`] —— playurl 的 `timelength`，
    ///    毫秒精度、服务端自己算、跟着 cid 走。是权威值。
    /// 2. `pages[current_cid].duration_secs` —— 详情接口（`view`）返回的每 P 时长。
    ///
    /// 第 2 级不是冗余：`timelength` 实测**偶尔缺失**，那时若没有它兜底，进度条
    /// 就又退回到"完全依赖内核探针"的老问题上（探针实测三种模式里两种全程报 0）。
    ///
    /// # 为什么必须按 `current_cid` 匹配，不能用 `pages.first()`
    ///
    /// 多 P 视频（合集 / 分P 列表）下 `pages[0]` 是**第一 P** 的时长。拿它当当前 P
    /// 的量程会有两个后果：续播判断 `saved < dur - 30` 用错基准（第一 P 短则
    /// 可能误判"接近片尾"而不续播），以及进度条按第一 P 的长度画（当前 P 较短时
    /// 会画到头之外）。两处原本都用了 `pages.first()`（2026-10-05 一起修）。
    fn pick_duration_secs(d: &VideoDetailModel) -> Option<f64> {
        if let Some(secs) = d.play_duration_secs
            && secs.is_finite()
            && secs > 0.0
            && secs <= 86_400.0
        {
            return Some(secs);
        }
        let page = d
            .pages
            .iter()
            .find(|p| p.cid == d.current_cid)
            .or_else(|| d.pages.first())?;
        // `duration_secs` 是 `u64`，0 = 详情接口没给（老接口偶尔如此），当"没有"。
        (page.duration_secs > 0).then(|| page.duration_secs as f64)
    }

    /// 把权威时长落进 [`Self::api_duration`]，并记录它来自哪一级来源。
    ///
    /// # 两个调用点（2026-10-05 补齐第二个）
    ///
    /// 1. [`PlayerMsg::StreamReady`] —— 换画质 / 换分P 那两条单独调
    ///    `play_stream_for_qn` 的路径，**在 `maybe_open` 之前**，所以内核第一次开始
    ///    报 `position()` 时量程就已经是对的。
    /// 2. 详情就绪 —— **首次加载与每次换片**都走这条（playurl 是在
    ///    `api::video` 的详情聚合里拉的，不派发 `StreamReady`）。补上这一处之前
    ///    这两条最常见的路径上 `api_duration` 恒为 `None`。
    ///
    /// 合理性检查与 `api::video::fetch_play_stream` 里那道一致（0 / >24h 视为没有）：
    /// 这里是**第二道**闸门，因为来源不止 playurl（还有详情接口的每 P 时长，
    /// 以及 `HealReload` 自愈路径重新拉的 playurl）。
    fn seed_api_duration(&self, secs: Option<f64>) {
        let secs = secs.filter(|s| s.is_finite() && *s > 0.0 && *s <= 86_400.0);
        self.api_duration.set(secs);
        // **无条件打点，含 `None`**（2026-10-05 教训）。
        //
        // 之前只在 `Some` 时打，于是"服务端没给 `timelength`"与"这条路径根本没
        // 被调用过"在日志里**长得一模一样**——都是 0 条 `[dur]`。我据此误判了一整
        // 轮（以为只是服务端没给），真实原因是**首次加载路径压根没派发
        // `StreamReady`**。
        //
        // 缺口的代价很具体：内核探针处于实测模式 A/C 时（`dur` 全程 0），
        // `clamp_duration` 两条来源全空 → `maximum=0` → 进度条死 + 时间显示
        // `--:--`（用户截图），而日志对此**一个字都没有**。
            diag(format!(
            "[dur] API 时长播种：{}（内核观测{}）",
            secs.map_or_else(|| "**无**".to_string(), |s| format!("{s:.2}s")),
            if secs.is_some() { "让位" } else { "接管" }
            ));
        }

    fn clamp_duration(&self, reported: f64) -> f64 {
        // ── 第 1 优先：API 时长（playurl 的 `timelength`）──
        //
        // 服务端自己算的、跟着 cid 走的权威值。有它就**完全不看内核报什么**。
        //
        // 之前没有这一层,整个进度条的量程都吊在内核 `Player::duration()` 上,而
        // 那是个**时有时无的探针**。实测同一份日志(2026-10-04)三种模式:
        // ```text
        // A  Opening dur=48.87  → Playing 全程 dur=0.00    真值一辈子只出现 1 次
        // B  Opening dur=0.00   → Playing 2.5s 后 170.50   真值迟到,之后稳定
        // C  Opening dur=524.17 → Playing 全程 dur=0.00
        // ```
        // 模式 A/C 下"连续 N 个 tick 同值才认"的判据**永远凑不满** —— 不是判据
        // 写错了,是这个输入根本不具备"可重复观测"的性质,对它做稳定性判断没有意义。
        //
        // 用 API 值还有个附带好处:`maximum` 从**第一帧**就是对的,用户不会再看到
        // "满条 → 突然变回正常"那种跳变。
        if let Some(api) = self.api_duration.get() {
            if api > 0.0 {
                return api;
            }
        }
        // ── 第 2 优先：内核观测（仅当 API 没给时才会走到）──
        //
        // 无效值（0 / 非有限）直接当"还没有"，且**不动观察计数** —— 否则一次
        // NaN 会把已经稳定的时长清掉，让进度条无端跳回"未知"。
        if !(reported.is_finite() && reported > 0.0) {
            return self.stable_duration.get();
        }
        let stable = self.stable_duration.get();
        // 已经稳定过：只认同一个值。真值要变（换源到另一个视频）由
        // `reset_for_new_bvid` 清零重算 —— 不在这里悄悄改，否则播放中途
        // `maximum` 跳一次，用户正拖着进度条时尤其莫名其妙。
        if stable > 0.0 {
            return if (reported - stable).abs() < 0.5 {
                stable
            } else {
                0.0
            };
        }
        // 还没稳定：连续 N 次报同一个值才承认。
        let cand = self.duration_candidate.get();
        let ticks = if (reported - cand).abs() < 0.5 {
            self.duration_candidate_ticks.get() + 1
        } else {
            self.duration_candidate.set(reported);
            1
        };
        self.duration_candidate_ticks.set(ticks);
        if ticks >= DURATION_STABLE_TICKS {
            self.stable_duration.set(reported);
        }
        self.stable_duration.get()
    }

    /// 一次性把缓冲前沿的**三个数据源**落进诊断日志（开面板时打一次）。
    ///
    /// 为什么需要：这三者有一条**推断链**，而"缓冲 % 恒为 0"这个症状可以由链上
    /// 任意一环断开造成，光看面板分不清是哪一环：
    ///
    /// ```text
    /// 内核 cache_end ──(可信?)──> max_*_cache_end ──(÷ content_length)──> 缓冲 %
    ///       ↑                        ↑
    ///   面板「可跳转范围」      面板「已缓冲」/ 小浮窗「缓存 %」
    /// ```
    ///
    /// 实测事故（2026-10-04，用户截图）：面板「已缓冲（视频）0.0%（前沿 0.0）」而
    /// 同一面板下方「可跳转范围（视频）4.2 – 29.7 MB」**有真实数据** —— 说明内核
    /// `cache_end` 非零，断的是中间那环（单调前沿没推进）。但当时没有日志区分
    /// "内核没给"与"被 `diag_trusted` 按住"两种可能，只能靠读代码猜。
    ///
    /// 这段把三环的原始值一次打全，下次同样症状**看一眼日志就能定位**，
    /// 不用再复现+读代码+猜。
    fn log_cache_frontier_chain(&self) {
        let v = &self.diag_net.video;
        let a = &self.diag_net.audio;
        diag(format!(
            "[frontier] 内核 v(cache_end={} cache_start={} len={:?}) a(cache_end={} len={:?}) \
             || 单调 v={} a={} || 可信={} 实例={} 冻结={}",
            v.cache_end,
            v.cache_start,
            v.content_length,
            a.cache_end,
            a.content_length,
            self.max_video_cache_end.get(),
            self.max_audio_cache_end.get(),
            diag_trusted(),
            live_player_instances(),
            self.frontier_frozen.get(),
        ));
    }

    /// 每秒打一行「位置 / 时长 / 三处显示源」的对照（诊断面板开着时）。
    ///
    /// 为什么必须把这几项**并排**打出来：用户报过两个看似无关的症状，而它们
    /// 实际是同一条链上的两个断点：
    ///
    /// - 「进度条刚点进就满条，且左右时间对不上」——实测数值 `pos=816s` 对
    ///   `dur=219s`（比值 **372%**），滑块被顶到最右只是这个越界的**表现**，
    ///   而 `13:36 / 3:39` 是同一对数字的另一种写法。**不是格式化错，是数据本身
    ///   越界**。
    /// - 「缓冲 0.0%」——同一张截图里 `content_length` 是有值的，所以不是除零。
    ///
    /// 而越界可能来自三个不同的源（`shown_pos` 的三条分支），**从面板上分不出来**
    /// ——它们都只显示最终那个 `position`。所以这里把内核原始 `pos`/`dur`、
    /// `shown_pos`、seek 锁的目标、以及单调前沿一起打全，下一次复现看一眼日志
    /// 就能定位到具体是哪一支。
    fn log_position_chain(&self) {
        let shown_pos = self.last_shown_pos.get() as f64 / 1000.0;
        let dur = self.play_state.duration;
        let pos = self.play_state.position;
        diag(format!(
            "[pos] 内核 pos={:.1}s dur={:.1}s || API={} || shown_pos={:.1}s play_state.pos={:.1}s \
             play_state.dur={:.1}s || seek_lock: 目标={}ms 上次seek={}ms ago || 单调前沿={} \
             || 越界={}",
            pos,
            dur,
            match self.api_duration.get() {
                Some(s) => format!("{s:.1}s"),
                None => "无".to_string(),
            },
            shown_pos,
            pos,
            self.play_state.duration,
            self.last_seek_target.get(),
            now_ms().saturating_sub(self.last_seek_at.get()),
            self.max_video_cache_end.get(),
            if dur > 0.0 && pos > dur * 1.02 {
                "位置超时长"
            } else {
                "-"
            },
        ));
    }

    /// 流诊断大浮窗（点击视频区左上角小浮窗展开）：完整流状态 + 内核统计。
    ///
    /// 每一项的存在理由见报告；三条口径约定（都直接回应用户"数据要真实"）：
    /// 1. **已缓冲 = 单调前沿**（`max_*_cache_end`，与控制条缓存条同源）——
    ///    `cache_end` 是滑动窗口前沿，seek 回退会掉回去，直接展示会让人以为
    ///    "缓冲倒退了"；真实可跳转范围单列一行（可跳转范围）；
    /// 2. **下载速度同时给两个口径**：差分（突发，慢网段传输中会长时间为 0）
    ///    与 `est_bps`（源内 2s EMA，策略判定用的可信值）；
    /// 3. **帧率优先给"每秒速率"**：累计计数（旧版）在播放中看不出当前状况。
    fn diagnostic_panel(&self, cx: &mut ViewContext<Self>, data: &PlayerUiData) -> View {
        let detail = match &data.detail {
            Some(d) => d,
            None => return StackPanel::new().into(),
        };
        // 面板尺寸：按**视频区实测尺寸**（`surface_size`，`on_surface` 每次 Metrics
        // 都写；首帧还是 0 → 取下限）算外框，再拆出滚动区高与内容列宽。
        let (area_w, area_h) = self.surface_size.get();
        let (panel_width, panel_height) = diag_panel_size(area_w, area_h);
        let scroll_height = diag_scroll_height(panel_height);
        let play = &self.play_state;
        let net = &data.net;
        let snap = &data.stats;
        let stats = &snap.stats;
        let rates = &snap.rates;
        let pos = play.position;
        let dur = play.duration;
        let pos_pct = if dur > 0.0 {
            (pos / dur * 100.0).min(100.0)
        } else {
            0.0
        };
        let v = &net.video;
        let a = &net.audio;
        // 单调前沿**是否被冻结**（多实例并存时无法采信内核槽，见 `frontier_frozen`）。
        //
        // 冻结时下面两行必须显示"不可采信"，**不能显示 `0.0%`** —— 后者会被读成
        // "缓冲是零 / 功能坏了"，而同一张表里「可跳转范围」「累计下载」「文件大小」
        // 全都有数据，用户看到的就是自相矛盾（2026-10-05 实测事故）。
        let frontier_frozen = self.frontier_frozen.get();
        // 冻结时**不只说"不可用"，还给出当前窗口占全片的百分比** ——
        // 「可跳转范围」那行的数据来自内核 demux 窗口，**不需要单调保护**，
        // 所以多实例时它照样是真的。让用户在这一行就还能得到一个可用结论
        // （"当前位置前后这一段是下好的"），而不是只得到一句拒绝回答。
        let window_pct = |len: Option<u64>, start: u64, end: u64| {
            len.filter(|t| *t > 0)
                .map(|t| (end.saturating_sub(start)) as f64 / t as f64 * 100.0)
                .unwrap_or(0.0)
        };
        let frozen_note = |len: Option<u64>, start: u64, end: u64| {
            format!(
                "—（多实例并存，单调前沿不可采信）· 当前窗口 {:.1}%　关掉多余窗口即恢复",
                window_pct(len, start, end)
            )
        };
        let frontier_note = if frontier_frozen {
            frozen_note(v.content_length, v.cache_start, v.cache_end)
        } else {
            String::new()
        };
        // 单调缓冲前沿（历史最高）——与控制条缓存条同一口径，见 `advance_cache_frontier`。
        let frontier_v = self.max_video_cache_end.get();
        let frontier_a = self.max_audio_cache_end.get();
        let cache_v_pct = v
            .content_length
            .map(|t| {
                if t > 0 {
                    (frontier_v as f64 / t as f64 * 100.0).min(100.0)
                } else {
                    0.0
                }
            })
            .unwrap_or(0.0);
        let cache_a_pct = a
            .content_length
            .map(|t| {
                if t > 0 {
                    (frontier_a as f64 / t as f64 * 100.0).min(100.0)
                } else {
                    0.0
                }
            })
            .unwrap_or(0.0);
        let speed_v_mb = v.download_speed_bps / 1_048_576.0;
        let speed_a_mb = a.download_speed_bps / 1_048_576.0;
        let est_v_mb = v.est_bps / 1_048_576.0;
        let est_a_mb = a.est_bps / 1_048_576.0;
        let downloaded_v_mb = v.downloaded_bytes as f64 / 1_048_576.0;
        let downloaded_a_mb = a.downloaded_bytes as f64 / 1_048_576.0;
        // 「平均每个请求收回多少字节」= 请求画像的两个**同口径**进程级单调量
        // 相除（**不能**拿 `downloaded_bytes` 去除——那是源级计数，换源即归零，
        // 会把商拖成伪均值，理由见 `StreamDiag::http_request_bytes`）。
        // 请求数还是 0（本条流一次 Range 请求都没发过）时显式给 "—"：用 0 做
        // 分母只会得到假 0 KB，比留空更容易被读成"每请求 0 字节"。
        let avg_request_text = |bytes: u64, requests: u64| -> String {
            if requests == 0 {
                return "—".to_string();
            }
            let kb = bytes as f64 / requests as f64 / 1024.0;
            if kb >= 1024.0 {
                format!("{:.2} MB/请求", kb / 1024.0)
            } else {
                format!("{kb:.0} KB/请求")
            }
        };
        let qn_text = detail
            .qualities
            .iter()
            .find(|(q, _)| *q == detail.current_qn)
            .map(|(_, s)| s.clone())
            .unwrap_or_else(|| "未知".to_string());
        // 状态：旧版只有"缓冲中/播放中/已暂停"三态——没开流、已结束、open 失败
        // 都显示"已暂停"，与事实不符（用户按"反映真实情况"提的就是这类）。
        let status_text = if self.ended {
            "已结束".to_string()
        } else if play.buffering {
            "缓冲中".to_string()
        } else if play.is_playing {
            "播放中".to_string()
        } else if let Some(e) = self.open_error.as_deref() {
            // open 失败的原因（网络/风控/权限/登录）比"已暂停"有用得多
            format!("打开失败：{e}")
        } else if self.opened_once.get() {
            "已暂停".to_string()
        } else {
            "未开始播放".to_string()
        };
        // 流类型：DASH 双流（video+audio m4s）优先；全无时显示具体失败原因
        // （网络/风控/权限/登录），诊断面板可直接定位
        let stream_type = if detail.dash_video_url.is_some() && detail.dash_audio_url.is_some() {
            "DASH 双流".to_string()
        } else {
            detail
                .play_error
                .as_deref()
                .map(|e| format!("无播放地址：{e}"))
                .unwrap_or_else(|| "无播放地址".to_string())
        };
        // 当前源：**以内核诊断槽为准**（= 真正在拉流的 host）。旧版另有两行
        // 「视频源 / 音频源」读的是 `detail` 里的**请求 URL** host——换源之后
        // 那里还是最初那一个，与"当前源"互相打架，已删。
        let host_of_stream = |s: &StreamDiag| -> String {
            if !s.active {
                return "未开流".to_string();
            }
            let host = if s.active_host.is_empty() {
                "-"
            } else {
                s.active_host.as_str()
            };
            if s.candidate_count > 1 {
                format!(
                    "{}（{}/{} 候选 · 自动换源）",
                    host,
                    s.active_idx + 1,
                    s.candidate_count
                )
            } else {
                format!("{host}（单源）")
            }
        };
        // 源策略（设置页 CDN 选择）：default=官方直链 / backup=备用优先 /
        // 具体镜像名=host 替换。展示当前生效模式，与当前源 host 对照可
        // 直接看出"选的镜像是否真的在用"。
        // 源策略（设置页 CDN 选择）：**自适应模式优先判**——那模式下
        // `current_name()` 返回的是"自适应当下选中的那条线路"，直接按名字分支会
        // 把它显示成"镜像 xxx"，让人以为用户在手动指定。
        let source_policy = if cdn::is_auto() {
            "自适应（推荐，软件自动挑）".to_string()
        } else {
            match current_name().as_str() {
                "default" => "手动：官方直链（B站自动分配）".to_string(),
                "backup" => "手动：备用 URL 优先".to_string(),
                other => format!("手动：镜像 {other}"),
            }
        };
        // 策略当前动作：过渡提示（换源/降档/网络较慢）就是策略在界面上的投影，
        // 面板把它显式化，省得用户去猜"现在到底在干什么"。
        let notice_text = self
            .switch_notice
            .clone()
            .unwrap_or_else(|| "无".to_string());
        let has_audio = detail.dash_audio_url.is_some();
        let white = Color {
            a: 255,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        };

        let mut diag_body: Vec<View> = vec![
            diag_section("播放"),
            diag_row(
                "进度",
                format!(
                    "{} / {}（{:.0}%）",
                    fmt_duration(pos as u64),
                    fmt_duration(dur as u64),
                    pos_pct
                ),
            ),
            diag_row("状态", status_text),
            diag_row("画质", qn_text),
            // ★ 编码 + 声明码率。三个数必须**分开摆**，不能合并成一个"码率"：
            //
            // | 显示项 | 来源 | 会不会变 | 含义 |
            // |---|---|---|---|
            // | 编码 | `dash.video[].codecs` | 一个视频固定 | 这条流是 AVC/HEVC/AV1 哪条 |
            // | **声明码率** | `dash.video[].bandwidth` | 一个视频固定 | 服务端说"这档**应该**多少码率" |
            // | **实测吞吐** | 内核 `est_bps`（见下方「下载速度」） | 实时波动 | 你**实际**能收到多少 |
            //
            // 前两个是**声明**、第三个是**测量**，混在一起就是"数字骗人"。
            //
            // 而播放时的实测吞吐**天然低于**下载速度 —— 播放器只按需拉、不跑满
            // 带宽，多出来的部分进缓冲。所以判据不是"实测 < 下载速度 = 有问题"，
            // 而是「实测 ≥ 声明码率 = 够播」。这一行直接把这个结论算出来，否则用户
            // 要自己拿两行数字做除法。
            diag_row("编码", {
                match detail.current_codec {
                    Some(c) => format!("{}（{}）", c.label(), detail.current_codec_name),
                    None => "未取流".to_string(),
                }
            }),
            diag_row("声明码率", match detail.current_bandwidth {
                None => "未取流".to_string(),
                Some(bw) => {
                    let declared_mb = bw as f64 / 1_048_576.0;
                    // 复用本作用域已算好的 `est_v_mb`（内核 `est_bps`，2s EMA =
                    // 策略判定的真值），不另算一遍 —— 两处各算一次迟早单位会漂。
                    // 不用突发行：突发行采样粒度是 1s、抖动大，拿它算余量会频繁
                    // 误报"不够播"。
                    let verdict = if v.whole_file_cached {
                        // 整片已下完 → 吞吐必然 0，说成"不够播"是纯误导。
                        "已完整缓冲".to_string()
                    } else if est_v_mb <= 0.0 {
                        "（暂无实测值）".to_string()
                    } else if est_v_mb >= declared_mb {
                        format!("够播，余量 {:.0}%", (est_v_mb / declared_mb - 1.0) * 100.0)
                    } else {
                        format!(
                            "实测只有 {:.0}% —— 不够播，该换编码或降档",
                            est_v_mb / declared_mb * 100.0
                        )
                    };
                    format!("{declared_mb:.2} MB/s · {verdict}")
                }
            }),
            diag_row("流类型", stream_type),
            diag_row("倍速", format!("×{:.2}", play.rate)),
            diag_row("本轮换源", format!("{} 次", v.host_epoch)),
        ];
        // 「本轮换源 N 次」下面紧跟**内核给的原因**（用户截图里的缺口：只看到
        // "换源 14 次"，看不到为什么换——只有计数没有原因本身就是缺陷）。
        // **原样展示内核字符串**（不解析、不改写成第二套说法，避免"内核说一套、
        // 宿主说一套"）；内核约定空串 = 本轮还没换过 → 整行不渲染。
        if let Some(reason) = switch_reason_text(&v.switch_reason) {
            diag_body.push(diag_row(SWITCH_REASON_LABEL, reason));
        }
        diag_body.extend([
            diag_row("提示", notice_text),
            // ★ 取流失败状态（用户 2026-10-06 要求在诊断窗里能看到这个，
            // "以防没解决好"）。之前只有 UI 上的一句提示 + 一条日志，诊断窗里
            // **看不到**"这次到底有没有取到地址"，于是"打不开"与"打开了但没播"
            // 在诊断窗里长得一模一样。
            //
            // 三态显式区分，别让"未知"和"没有"混为一谈：
            //   · `d_dash_video`/`d_dash_audio` 任一为 None → 写明缺哪一条
            //   · `play_error` 有值 → 原样展示（那是服务端/风控给的原因）
            //   · 两者都正常 → 「正常」
            diag_row("取流", {
                let no_v = detail.dash_video_url.is_none();
                let no_a = detail.dash_audio_url.is_none();
                match (no_v, no_a, detail.play_error.as_deref()) {
                    (false, false, None) => "正常".to_string(),
                    (false, false, Some(e)) => format!("地址已取到，但带错误标记：{e}"),
                    (tv, ta, err) => {
                        let mut s = String::from("✗ 没取到播放地址（");
                        if tv {
                            s.push_str("视频流缺");
                        }
                        if ta {
                            if tv {
                                s.push('+');
                            }
                            s.push_str("音频流缺");
                        }
                        s.push(')');
                        if let Some(e) = err {
                            s.push_str(" · 原因：");
                            s.push_str(e);
                        }
                        s.push_str(" · 日志搜 [play_url:empty] 看响应原貌");
                        s
                    }
                }
            }),
            diag_section("源"),
            diag_row("源策略", source_policy),
            diag_row("当前源（视频）", host_of_stream(v)),
        ]);
        if has_audio {
            diag_body.push(diag_row("当前源（音频）", host_of_stream(a)));
        }
        // ---- 自适应选路（**看得见它在做什么**）----
        //
        // 这一节回应用户最核心的抱怨："我分不清你实际用的是好还是坏"。行文本与
        // 数据口径全部由 `prefs::net_adaptive` 提供（那里是测量的唯一真源），
        // 这里只负责摆出来：自适应选中的线路、它快在哪（速度/延迟/评分）、
        // 备选、以及评分口径与探测流量（**全部是真实测量值，不是配置回显**）。
        diag_body.push(diag_section("自适应选路"));
        // 模式行 + **切换按钮**（用户要求"面板里也提供自适应选项"）：播放中直接
        // 切，不必跑设置页。按钮只调 `cdn::switch_mode`——真源是
        // `cdn_route_mode.json` / `cdn::Mode`，与设置页的模式下拉走同一个映射
        // （`cdn::mode_selection_input`），面板里不另存状态、也不触发探测。
        let route_mode = mode();
        diag_body.push(diag_row(
            "选路方式",
            format!("{}（当前）", route_mode.label()),
        ));
        diag_body.push(
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .children((
                    text_block(route_mode.explain())
                        .font_size(12.0)
                        .foreground(kit::text_secondary())
                        .text_wrapping(TextWrapping::Wrap),
                    Button::new()
                        .style(ButtonStyle::Subtle)
                        .on_click(cx.message(PlayerMsg::RouteModeChanged(route_mode.toggled())))
                        .content(route_mode.switch_action_label()),
                ))
                .into(),
        );
        for (label, value) in diag_rows() {
            diag_body.push(diag_row(&label, value));
        }
        // 统一供给口径（给"缓冲/画质/选路读同一个数"用的那一份事实）：
        // `未知` 必须原样显示成"未知"——它**不是**"充裕"（见 net_adaptive 模块头）。
        diag_body.push(diag_row("供给口径（统一）", supply_line()));
        diag_body.push(diag_row(
            "文件大小",
            format!(
                "视频 {} + 音频 {} MB",
                mb_text(v.content_length),
                if a.active || has_audio {
                    mb_text(a.content_length)
                } else {
                    "-".to_string()
                }
            ),
        ));
        // 缓冲：**前沿单调**（= 已缓冲过 / 已下载过的最高位置，与控制条缓存条
        // 同一口径），条形图即它在整个文件中的百分比。
        diag_body.extend([
            diag_section("缓冲"),
            diag_row(
                "已缓冲（视频）",
                if frontier_frozen {
                    frontier_note.to_string()
                } else {
                    format!(
                        "{cache_v_pct:.1}%（前沿 {:.1} / {} MB）",
                        frontier_v as f64 / 1_048_576.0,
                        mb_text(v.content_length)
                    )
                },
            ),
            // 冻结时条形图归零：条形图没有"不可用"这个状态，而**空条比画一条
            // 不可信的条诚实**（画了会被读成"缓冲真的只有这么点"）。
            ProgressBar::new()
                .value(if frontier_frozen { 0.0 } else { cache_v_pct })
                .minimum(0.0)
                .maximum(100.0)
                .height(4.0)
                .into(),
            // 可跳转范围 = 内核 demux 窗口 [cache_start, cache_end]：**这才是
            // "拖过去零等待"的真实范围**（窗口会随 seek 重建，所以它确实会移动
            // /变小，这是事实；而"已缓冲"那行是历史最高，不会倒退）。
            diag_row(
                "可跳转范围（视频）",
                format!(
                    "{:.1} – {:.1} MB（窗 {:.1} MB）",
                    v.cache_start as f64 / 1_048_576.0,
                    v.cache_end as f64 / 1_048_576.0,
                    (v.cache_end.saturating_sub(v.cache_start)) as f64 / 1_048_576.0
                ),
            ),
        ]);
        if has_audio {
            diag_body.extend([
                diag_row(
                    "已缓冲（音频）",
                    if frontier_frozen {
                        frozen_note(a.content_length, a.cache_start, a.cache_end)
                    } else {
                        format!(
                            "{cache_a_pct:.1}%（前沿 {:.1} / {} MB）",
                            frontier_a as f64 / 1_048_576.0,
                            mb_text(a.content_length)
                        )
                    },
                ),
                ProgressBar::new()
                    .value(if frontier_frozen { 0.0 } else { cache_a_pct })
                    .minimum(0.0)
                    .maximum(100.0)
                    .height(4.0)
                    .into(),
                diag_row(
                    "可跳转范围（音频）",
                    format!(
                        "{:.1} – {:.1} MB（窗 {:.1} MB）",
                        a.cache_start as f64 / 1_048_576.0,
                        a.cache_end as f64 / 1_048_576.0,
                        (a.cache_end.saturating_sub(a.cache_start)) as f64 / 1_048_576.0
                    ),
                ),
            ]);
        }
        // 下载速度两个口径都要给（用户问"下载速度是否可信"）：
        // · 突发 = 宿主字节差分（**实际粒度 = 宿主 1s 的 FPS 采样周期**：`fps_tick`
        //   由 `PlayerMsg::Fps` 的 1s 链驱动，那里的 `dt_s >= 0.3` 只是"别在
        //   同秒内重复采样"的下限守卫，并不存在"0.3s 差分"）——灵敏，但
        //   `downloaded_bytes` 只在**段完成**时累加，慢网下传输期恒 0（源内注释
        //   明确警告"不可用于策略判定"）；
        // · 均值 = 内核 est_bps（2s 滑动 EMA）——跨 poll 平滑，策略判定的真值。
        diag_body.extend([
            diag_row(
                "下载速度（视频）",
                if v.whole_file_cached {
                    // **不许把"不需要下载"显示成"没有了"**：整片下完后突发与均值
                    // 必然都是 0，直接打 `0.00 MB/s` 会让用户以为断网、去换源。
                    "已完整缓冲（本片已下完，无需再下载）".to_string()
                } else {
                    format!("突发 {speed_v_mb:.2} · 均值 {est_v_mb:.2} MB/s")
                },
            ),
            // 升档判据吞吐：**估算值，不是测量值**（文案统一由
            // `policy::link_estimate_label` 给，带 `≈` 与"估算"字样）。
            //
            // 为什么面板必须单独给这一行：窗口满时 `est_bps` 被背压钳到消费
            // 速率（上一条"均值"也随之失真），**升档判据此时读的不是它**，
            // 而是宿主在"窗口未满"时段记住的真实链路吞吐。不摆出来，用户就
            // 无法理解"为什么下载速度只有 3Mbps 还给我升到 1080P60"。
            diag_row("升档判据吞吐", {
                let tp = self.link_tp.get();
                let mut text = format!(
                    "{} · 采样 {} 次",
                    policy::link_estimate_label(tp.estimate_bps()),
                    tp.samples()
                );
                if tp.penalized() > 0 {
                    text.push_str(&format!(" · 升档后被证伪 {} 次", tp.penalized()));
                }
                text
            }),
            diag_row("预取段（视频）", format!("{} 段", v.prefetch_in_flight)),
            diag_row("累计下载（视频）", format!("{downloaded_v_mb:.1} MB")),
            // HTTP 请求画像（把"是不是被 CDN 限速"变成可实测数字）：
            // · 次数 = 内核累计**已发出**的 Range 请求数（含重试与断点续传）；
            // · 均 KB/请求 = 累计已收字节 ÷ 请求数（两个同口径进程级单调量）；
            // · 次/秒 = 宿主 1s 采样差分（口径见 `StreamDiag::http_req_per_s`）。
            // 三个数要配着「预取段（视频）」读：请求速率长期贴着并发上限而
            // 均值贴着段上限 → 流水线已满、瓶颈在链路；速率明显低于
            // 在飞/段耗时 → 流水线空转（补充逻辑问题，加并发无用）。
            diag_row(
                "HTTP 请求（视频）",
                format!(
                    "{} 次 · 均 {} · ≈{:.1} 次/秒",
                    v.http_requests,
                    avg_request_text(v.http_request_bytes, v.http_requests),
                    v.http_req_per_s
                ),
            ),
        ]);
        if a.active || has_audio {
            diag_body.extend([
                diag_row(
                    "下载速度（音频）",
                    if a.whole_file_cached {
                        "已完整缓冲（音频已下完，无需再下载）".to_string()
                    } else {
                        format!("突发 {speed_a_mb:.2} · 均值 {est_a_mb:.2} MB/s")
                    },
                ),
                diag_row("预取段（音频）", format!("{} 段", a.prefetch_in_flight)),
                diag_row("累计下载（音频）", format!("{downloaded_a_mb:.1} MB")),
            ]);
        }
        // 渲染耗时细分：**"tick 多少 ms 花在哪"只有这里能回答**。
        // 数据是内核 `PresenterRuntimeSnapshot` 里同一次 `render_tick` 的五段
        // `Instant` 差值（原样搬，不重算）——`tick` 与宿主的 `tick_avg` 是同一
        // 件事，其余四项是它的构成项。真机现象：Playing 时 `tick` 从 `0.05ms`
        // 跳到 `11ms`（UI 120fps → 60fps），这一栏能一眼分出是谁：
        //   · `泵v` 大 → 视频帧取走/上传（配合右侧帧计数看是否走了 CPU 回退）；
        //   · `弹幕` 大 → 弹幕计划/字形；
        //   · `render` 大而 `gpu` 小 → CPU 侧提交慢；两者同量级 → GPU 真慢。
        diag_body.push(diag_section("渲染耗时（每帧）"));
        // 数值表（而不是一行塞 5 个数字的长串）：每项一列、列宽固定、数字右对齐 +
        // 等宽字体，名称在数值上方。理由见 `diag_metric_row` 的注释；**五项数据一项
        // 不少**（tick / 泵v / 弹幕 / render / gpu，单位 ms 提到列名上）。
        let tick_ms = |d: Duration| format!("{:.2}", d.as_secs_f64() * 1000.0);
        diag_body.push(diag_metric_row(
            "tick 分解",
            vec![
                (tick_ms(self.diag_stats.tick_breakdown.tick), "tick ms"),
                (tick_ms(self.diag_stats.tick_breakdown.pump_video), "泵v ms"),
                (tick_ms(self.diag_stats.tick_breakdown.danmaku), "弹幕 ms"),
                (tick_ms(self.diag_stats.tick_breakdown.render), "render ms"),
                (tick_ms(self.diag_stats.tick_breakdown.gpu), "gpu ms"),
            ],
        ));
        diag_body.push(diag_metric_row(
            "视频帧导入路径",
            vec![
                (
                    self.diag_stats.tick_breakdown.zero_copy_frames.to_string(),
                    "零拷贝",
                ),
                (
                    self.diag_stats.tick_breakdown.hardware_frames.to_string(),
                    "硬解",
                ),
                (
                    self.diag_stats
                        .tick_breakdown
                        .cpu_fallback_frames
                        .to_string(),
                    "CPU 回退",
                ),
            ],
        ));
        // `present 分布`：**单点采样不代表这一秒的水平**。`present` 字段是
        // **最后一次**调用的耗时（一秒只留一个采样），真机 498 秒摊开是
        // p50=0.41ms / p90=1.11ms / p99=14.55ms —— 单点既可能报 0.32ms
        // （看着很好）也可能报 1.88ms（看着很糟），都不代表这一秒的真实水平。
        // 这一行给的是**累计量**的分布：
        //   · `均值` = 累计耗时 ÷ 累计次数（不是"最后一次"）；
        //   · `>8ms` 持续增长 = **"在等合成器一帧"**（8ms ≈ 120Hz 的一帧预算
        //     8.33ms；这条判读是实测得出的）。它增长时，继续优化我们自己的
        //     计算没有意义；
        //   · `总次数` 是均值的分母，也是"这一秒到底有没有采样"的判据 —— 为 0
        //     时均值/最大显示 `—`（`0.00ms` 会被读成"很快"，见
        //     `present_mean_ms_text`）。
        diag_body.push(diag_metric_row(
            "present 分布",
            present_dist_cells(&self.diag_stats.tick_breakdown),
        ));
        // `面板 / 合成`：**"面板现在跑在几 Hz"的直接读数**，也是分辨两种
        // "60fps"的唯一一行：
        //   · `面板 Hz` 掉到 60 附近 = 面板/系统**真的切到了 60Hz**（vblank
        //     本身变慢；结构体文档注明这条为实测判读）；
        //   · 若 `面板 Hz` 仍接近 120 而 `提交/vbl`≈0.500，则是合成器在我们
        //     这条链上按 60Hz 消费 —— 与上一条成因不同、修法也不同；
        //   · `上屏/vbl` 与 `提交/vbl` 不等即存在"提交了但没上屏"的帧。
        // 三格全部过 `GetFrameStatistics` 可用性门禁：不可用时显示 `(不可用)`
        // 而不是数字（内核对这三项**保持上次读数**，照数字显示就是拿旧值冒充
        // 当前值）。
        diag_body.push(diag_metric_row(
            "面板 / 合成",
            panel_sync_cells(&self.diag_stats.tick_breakdown),
        ));
        // `叠加上传`：**"跳过内容未变的上传"是否真的生效**的直接证据。
        //   · `上传 次` = 叠加层平面**真正执行**上传的累计次数；
        //   · `上传量` = 上传总字节数（单位跟着数字走：`0B` / `7.91M` / `1.63T`）；
        //   · `跳过 次` = 因内容与上次**逐字节相同**而跳过上传的累计次数。
        // 判读（静态字幕期间）：`跳过`持续增长而 `上传` 基本不动 —— 这就是跳过
        // 生效；字幕换句时 `上传` 跳一次。若跳过失效，三格会一起涨（`上传量`
        // 随每帧上传膨胀），"只涨跳过"的形态消失。
        diag_body.push(diag_metric_row(
            "叠加上传",
            overlay_upload_cells(&self.diag_stats.tick_breakdown),
        ));
        // 弹幕合并（`core::danmaku_merge` 引擎，宿主层在喂内核之前跑）：
        // 数字全部来自真实合并前后的条数，**任何视频上都能看到这一行**——
        // 没有重复弹幕时也会显示"无重复"，否则用户会以为功能没生效（这正是
        // 这一整套反馈存在的理由：不必专门去找刷屏视频才能验证）。
        diag_body.push(diag_section("弹幕"));
        diag_body.push(diag_row(
            "合并前后",
            self.danmaku_merge_stats
                .as_ref()
                .map(|s| s.summary())
                .unwrap_or_else(|| "尚未拉到弹幕".to_string()),
        ));
        diag_body.push(diag_row(
            "合并参数",
            self.danmaku_merge_stats
                .as_ref()
                .map(|s| s.params.clone())
                .unwrap_or_else(|| "—".to_string()),
        ));
        // 字号放大：pakku 的"合并后把簇代表放大"是合并最看得见的效果之一，但它
        // **只在簇大小达到门槛时**才发生。不把这条统计摆出来，用户看到"字号没变"
        // 就无法区分"这个视频的弹幕没密到门槛"和"放大功能没生效"——这两件事的
        // 表象完全一样。文案由 `DanmakuMergeStats::enlarge_summary()` 给，它在
        // 没有放大时会说明原因（而不是留空）。
        diag_body.push(diag_row(
            "字号放大",
            self.danmaku_merge_stats
                .as_ref()
                .map(|s| s.enlarge_summary())
                .unwrap_or_else(|| "尚未拉到弹幕".to_string()),
        ));
        // 弹幕屏蔽（内核 `danmaku::rules` + `dfm_core::filters`）：**内核实际拦掉了
        // 多少条、分别因为什么**。数据来自 `runtime_snapshot().current_danmaku_prepared`
        // （`DanmakuPreparedStats.filter_breakdown`），所以能回答"我配的屏蔽词到底
        // 生效没有"——没有任何屏蔽时这行会显示"屏蔽 0 / N"，而不是消失（0 本身也
        // 是用户要的信息：它把"没配规则"和"配了但不命中"区分开了）。
        diag_body.push(diag_row(
            "屏蔽命中",
            self.diag_stats.danmaku_prepared.filter_summary(),
        ));
        diag_body.push(diag_row("屏蔽规则", self.danmaku_style.rule_summary()));
        // 规则写错（正则语法错误 / 类型名不认识）时**不会生效也不会报错**，用户看到
        // 的现象是"配了不管用"。这一行只在真的出错时出现，且给出条数。
        if self.diag_stats.danmaku_rule_errors > 0 {
            diag_body.push(diag_row(
                "规则错误",
                format!(
                    "{} 条未生效（正则语法错误或类型名不认识）",
                    self.diag_stats.danmaku_rule_errors
                ),
            ));
        }
        // 内核：**每秒速率优先**（累计计数在播放中不反映当前状况）。三档帧率必须
        // 分清，它们来自三个不同的计数字段（Erika `PresenterStats`）：
        //   · 解码 = `decoded_video_frames`——内核解出了多少视频帧；
        //   · 上屏 = `presented_video_frames`——真的把**新的**视频帧画上屏的次数，
        //     这才是"视频帧率"，可以与解码帧率直接对比；
        //   · 合成 = `rendered_video_frames`——提交渲染的次数，**跟随显示器合成
        //     帧率**（30fps 视频在 120Hz 屏上 ≈120/s，含没换帧的重复 present）。
        // 以前把「合成」标成"上屏 fps"、把累计的渲染提交次数标成"上屏帧数"：那是
        // 把合成提交当视频帧率，Erika 字段文档明确警告过会得到远高于解码帧率的
        // 假数字。
        diag_body.extend([
            diag_section("内核"),
            // 三档帧率 = 三列（列名即口径），数值右对齐 + 等宽字体：每秒刷新时
            // 数字位数变化只会吸收在自己列内，整行不抖。单位 fps 提到列名上。
            diag_metric_row(
                "帧率（每秒）",
                vec![
                    (format!("{:.0}", rates.decode_fps), "解码 fps"),
                    (format!("{:.0}", rates.presented_fps), "上屏 fps"),
                    (format!("{:.0}", rates.render_fps), "合成 fps"),
                ],
            ),
            diag_metric_row(
                "帧计数（累计）",
                vec![
                    (stats.decoded_video_frames.to_string(), "解码"),
                    (stats.presented_video_frames.to_string(), "上屏"),
                    (stats.rendered_video_frames.to_string(), "合成"),
                ],
            ),
            diag_row(
                "背压丢弃",
                format!("本秒 +{}（累计 {}）", rates.drop_delta, stats.video_frame_backpressure_drops),
            ),
            diag_row(
                "渲染失败 / 空闲跳过",
                format!("{} / {}/s", stats.render_failures, rates.skip_delta),
            ),
            // 音频两个数各有来源、含义不同，**拆成两行**（曾经把 `audio_failures`
            // 显示成"音频欠载"——那数的是输出操作失败，与"供不上数据"无关）：
            //   · 欠载（下溢）帧 = `audio_output_underflow_frames`，与每秒日志行的
            //     "音频下溢累计"同源；
            //   · 输出失败 = `PresenterStats::audio_failures`，即 `pause` /
            //     `configure` / `push` / `start` / `stop` 返回 `Err` 的次数。
            diag_row("音频欠载(帧)", snap.audio_underflow_frames.to_string()),
            diag_row("音频输出失败", stats.audio_failures.to_string()),
        ]);
        // 面板内容几乎一定超过滚动区高度——套 `ScrollViewer`，滚动条按需出现。
        //
        // **内容根显式定宽**（`diag_content_width`）而不是让 `ScrollViewer` 去"解析"：
        // ① 每一行的可用宽度成了确定值 → `Wrap` 的排布约束 == 最终宽度，不会出现
        //    "按更宽的约束排好行、再按更窄的宽度被裁掉尾部"（`diag_row` 注释里有实测）；
        // ② 内容右缘比滚动区右缘内缩 `DIAG_SCROLLBAR_GUTTER`，**覆盖式滚动条
        //    （展开时约 12~16 DIP）永远压在留白上**，不压文字；
        // ③ `horizontal_alignment(Left)` 让这条留白整块留在右侧（`Stretch` + 显式宽度
        //    会退化成居中，留白被劈成左右各 8，等于没留）。
        let content_width = diag_content_width(panel_width);
        let body: View = Border::new()
            .width(content_width)
            .horizontal_alignment(HorizontalAlignment::Left)
            .content(
                StackPanel::new()
                    .spacing(6.0)
                    .keyed_children(
                        diag_body
                            .into_iter()
                            .enumerate()
                            .map(|(i, v)| KeyedView::new(format!("diag{i}"), v)),
                    ),
            )
            .into();
        let body_scroll: View = ScrollViewer::new()
            // 竖向滚动条按需出现；横向显式 Disabled。这不是"少设一个属性"的补救：
            // WinUI 的 `ScrollViewer.HorizontalScrollBarVisibility` 默认值**就是**
            // `Disabled`（Windows App SDK 元数据 `Microsoft.UI.Xaml.xml`：
            // "The default value is Disabled."），实测显式设置后内容列宽一字不差
            // （330 DIP）——写出来是为了把"这个滚动器只做竖向滚动"钉成代码里的意图，
            // 而不是依赖默认值（微软文档 "Scroll viewer controls"：竖向滚动的
            // ScrollViewer 就是"竖向三者之一 + 横向 Disabled"）。
            .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
            .vertical_alignment(VerticalAlignment::Stretch)
            .height(scroll_height)
            .content(body)
            .into();

        let header = Grid::new()
            .columns([GridLength::Star(1.0), GridLength::Auto])
            .children((
                text_block("流诊断")
                    .font_size(15.0)
                    .font_weight(FontWeight::BOLD)
                    .foreground(white)
                    .grid_column(0)
                    .horizontal_alignment(HorizontalAlignment::Left)
                    .vertical_alignment(VerticalAlignment::Center),
                // 关闭按钮右侧留 2 DIP：Subtle 按钮的 hover 底会在边缘处贴到面板描边上
                //
                // ⚠️ 2026-10-17 补：这句注释早就写了"留 2 DIP"，但代码里**并没有**
                // 那个内缩（`.margin` 在某次重构/迁移中丢了）—— 注释与代码不一致本身
                // 就是 bug：用户截图里右上角"圆角像被咬掉一块"，就是 Subtle 按钮
                // 自己画的矩形底/焦点框顶到了面板的圆角上。而 WinUI 的
                // `Border.CornerRadius` **不裁剪子元素**，所以只能靠"给按钮同样的
                // 圆角 + 内缩"来保证它落在圆角以内。
                Button::new()
                    .style(ButtonStyle::Subtle)
                    .corner_radius(8.0)
                    .margin(Thickness::new(0.0, 2.0, 2.0, 0.0))
                    .on_click(cx.message(PlayerMsg::SetDiagOpen(false)))
                    .grid_column(1)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .content("✕ 关闭"),
            ));
        // 标题下的分隔线：把"标题区"与"数据区"分开（视觉层级，不额外占高度——
        // 它就落在标题与滚动区之间的 12 DIP 间距里）。
        let header_divider: View = Border::new()
            .height(1.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .background(Color {
                a: DIAG_DIVIDER_ALPHA,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            })
            .into();
        let header_view: View = header.into();
        let header_block: View = StackPanel::new()
            .spacing(10.0)
            .children((header_view, header_divider))
            .into();

        Border::new()
            // ⚠️ 面板底**必须跟随主题**，不能写死深色（用户实测："流诊断窗口打开
            // 之后里面一片乌黑，什么字都看不到，完全不跟着主题走"）。
            //
            // 根因是**内外两套明暗打架**：面板内部所有文字走
            // `kit::text_primary()` / `text_secondary()`（那是对的，浅色下给深色
            // 字），而底是写死的 `0x1A1C21` 深色 —— 浅色主题下就成了"黑字画在
            // 黑底上"，一个字都读不出来。
            //
            // 用 `kit::card_bg()` 而不是自己算 alpha：卡片背景那一套已经处理了
            // "底要足够实、不能透到背后看不清字"，这里要的是同一个保证（浮层叠在
            // 视频画面上，画面明暗不定，底太透就彻底没法读）。
            .background(kit::card_bg())
            .border_brush(kit::card_border())
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(DIAG_PANEL_RADIUS)
            .padding(Thickness::uniform(DIAG_PANEL_PAD))
            .width(panel_width)
            .content(
                StackPanel::new()
                    .spacing(12.0)
                    .children((header_block, body_scroll)),
            )
            .into()
    }
}

// ───────────────────── 流诊断浮窗：尺寸 / 对齐常量（自适应，见 `diag_panel_size`）─────────────────────
//
// 尺寸不再写死：面板浮在**视频区**之上，就按视频区的实测尺寸（`surface_size`，
// `on_surface` 每次 Metrics 都写入，单位 DIP）算，并把结果钳在上下限内。

/// 面板外框宽度上下限（DIP）。
///
/// 下限 560 的理由是一条**可复算**的宽度账：标签列 118 + 间距 12 + 最宽的数值组
/// （`tick 分解`：5 列 × 52 + 4 × 6 = 284）+ 左右内边距 36 + 滚动条沟槽 16 = 466，
/// 560 还留 ~94 的余量；再算上 `帧率（每秒）` 这类带单位的列也放得下。
/// 上限 880：再宽只是把"标签 → 数值"的读数动线拉长（同屏可读性变差），没有信息增益。
const DIAG_PANEL_MIN_W: f64 = 560.0;
const DIAG_PANEL_MAX_W: f64 = 880.0;
/// 面板外框高度上下限（DIP）。下限 420 ≈ 标题 + 一屏 5~6 行（旧版固定值换算成
/// 面板整体是 456，所以"小窗口不更差"）；上限 980（1080 高的屏幕上仍留出上下边距）。
const DIAG_PANEL_MIN_H: f64 = 420.0;
const DIAG_PANEL_MAX_H: f64 = 980.0;
/// 面板与视频区边缘的最小间距（DIP）：浮窗贴边会显得像"贴纸"，也让"浮在画面上"
/// 的层次感消失。
const DIAG_PANEL_MARGIN: f64 = 16.0;

/// 面板圆角（DIP）。
///
/// **内外两层必须同值**：`diagnostic_panel` 自己画一层带圆角的底，外层定位容器
/// 也曾画过一层方角的底 —— 两者不同值时，四角就会露出外层的直角，看起来像
/// "圆角上多画了两个尖角"（2026-10-17 用户截图）。
const DIAG_PANEL_RADIUS: f64 = 12.0;
/// 面板内边距（DIP）。
const DIAG_PANEL_PAD: f64 = 18.0;
/// 面板"外壳"（非滚动部分）高度：上下内边距 36（`DIAG_PANEL_PAD` × 2）+ 标题行 32
/// （WinUI `Button` 的最小高 32 决定标题行高度）+ 标题分隔线 1 + 标题块内间距 10
/// + 标题块与滚动区间距 12 = 91 → 取 92（留 1 DIP 余量）。
const DIAG_PANEL_CHROME_H: f64 = 92.0;
/// 滚动区最小高度（DIP）：再挤也要能看到标题 + 两行。
const DIAG_SCROLL_MIN_H: f64 = 180.0;
/// 滚动条沟槽（DIP）。WinUI 的竖向滚动条是**覆盖式**的：它不占布局宽度，展开时
/// 盖住内容右缘约 12~16 DIP。本面板主动在右侧留出 16，文本行终点永远落在滚动条
/// 内侧（与评论区 `inner_shell` 的 16 是同一口径、同一个理由）。
///
/// 真机证据：用户截图里 `tick 分解` 的值被硬切成 `… gpu 0.00 m`，裁剪边界距内容区
/// 右缘 15 DIP（= 覆盖式滚动条的宽度，像素级测量见报告）；同一张图里所有行都没有
/// 越过这条边界。
const DIAG_SCROLLBAR_GUTTER: f64 = 16.0;
/// 内容列宽下限（DIP）。
const DIAG_CONTENT_MIN_W: f64 = 240.0;
/// 标签列宽（DIP）：等宽标签列 → 全表数值起点一致。118 覆盖最长标签
/// 「供给口径（统一）」（8 个 CJK ≈ 104）；更长的标签（`net_adaptive` 动态标签）
/// 折行，不挤压值列、也不被裁。
const DIAG_LABEL_W: f64 = 118.0;
/// 标签与值之间的横向间距（DIP）。
const DIAG_LABEL_GAP: f64 = 12.0;
/// 数值列宽（DIP）：Consolas 13 的单字符步进 ≈ 7.9 → `15.37`（5 字符）≈ 40，
/// 52 给符号与三位整数留余量。
const DIAG_NUM_W: f64 = 52.0;
/// 数值列之间的间距（DIP）：列里上方是名字（10.5px，"render ms" ≈ 48 DIP）、下方是
/// 数值，12 DIP 让相邻两列的名字不贴在一起。
const DIAG_NUM_GAP: f64 = 12.0;
/// 数值字体：Consolas —— 系统自带、等宽，数字逐位对齐（比例字体里 `1` 与 `8`
/// 宽度不同，每秒刷新时会看到整列左右微抖）。
const DIAG_NUM_FONT: &str = "Consolas";
/// 分组标题的上边距（DIP）：与内容区 6 DIP 行距合起来 = 组间 14 / 组内 6。
const DIAG_SECTION_GAP: f64 = 8.0;
/// 分组分隔线的 alpha（0~255）：极淡的一条白线，只用于分组，不抢文字。
const DIAG_DIVIDER_ALPHA: u8 = 28;

/// 诊断浮窗外框尺寸（DIP）：随视频区尺寸自适应。
///
/// 公式与理由：
/// * 宽 = `clamp(视频区宽 × 0.56, 560, 880)`，再不超过 `视频区宽 − 2×16`
///   （**小窗口不溢出**：面板永远比视频区窄 32 以上）。
/// * 高 = `clamp(视频区高 × 0.72, 420, 980)`，再不超过 `视频区高 − 2×16`。
/// * 尺寸还没测出来（0，首帧）→ 取**下限**：560 × 420，比旧版 420 × 456 更宽。
///
/// 取 0.56 / 0.72 的依据（而不是"拍脑袋"）：面板要盖住视频区一块面积，但又不能
/// 把画面挡到看不出内容。56% 宽 × 72% 高 ≈ 40% 的画面被遮住，剩下的四边仍能看到
/// 画面运动与构图；而 560 DIP 的下限保证"数值表一行放得下"这条硬要求。
///
/// **可用宽/可用高不设下限**（可以小到 0）：面板宁可被压进视频区，也不能反过来溢出
/// 视频区（早期版本给可用宽加了 320 的下限，结果 320 宽的视频区里会放下 320 宽的面板
/// ——`panel_grows_with_the_video_area_and_stays_inside_it` 测出了这个反向溢出）。
/// 极矮的视频区（低于 `DIAG_PANEL_CHROME_H + DIAG_SCROLL_MIN_H + 2×间距` = 304 DIP）
/// 里，面板已经到"标题 + 两行"的最小可用体量，这一档由视频区自身的边界收尾
/// （再压就没有可读性可言）；宽度方向没有这个问题——宽度永远 ≤ 视频区宽 − 32。
///
/// 尺寸表（视频区 → 面板外框 → 滚动区高，DIP，全部由上面两个公式算出）：
///
/// | 视频区     | 面板外框   | 滚动区高 |
/// |------------|------------|----------|
/// | 700×400    | 560×368    | 276      |
/// | 960×540    | 560×420    | 328      |
/// | 1280×720   | 717×518    | 426      |
/// | 1600×900   | 880×648    | 556      |
/// | 1920×1080  | 880×778    | 686      |
/// | 0×0（首帧）| 560×420    | 328      |
///
/// 对照：改前是固定 `420 宽`、滚动区 `380`（面板整体 ≈ 456）——宽度 +33%~+110%、
/// 高度在小窗口不变差、大窗口明显更舒展。
fn diag_panel_size(area_w: f64, area_h: f64) -> (f64, f64) {
    let avail_w = (area_w - 2.0 * DIAG_PANEL_MARGIN).max(0.0);
    let avail_h = (area_h - 2.0 * DIAG_PANEL_MARGIN).max(0.0);
    let width = if area_w > 0.0 {
        (area_w * 0.56)
            .clamp(DIAG_PANEL_MIN_W, DIAG_PANEL_MAX_W)
            .min(avail_w)
    } else {
        DIAG_PANEL_MIN_W
    };
    let height = if area_h > 0.0 {
        (area_h * 0.72)
            .clamp(DIAG_PANEL_MIN_H, DIAG_PANEL_MAX_H)
            .min(avail_h)
    } else {
        DIAG_PANEL_MIN_H
    };
    (width, height)
}

/// 滚动区高度（DIP）= 面板外框高 − 外壳高（标题/内边距/间距），下限
/// `DIAG_SCROLL_MIN_H`：矮窗口下靠区内滚动，标题与关闭按钮永远在可视区内。
fn diag_scroll_height(panel_h: f64) -> f64 {
    (panel_h - DIAG_PANEL_CHROME_H).max(DIAG_SCROLL_MIN_H)
}

/// 滚动区**内容列宽**（DIP）= 面板宽 − 左右内边距 − 滚动条沟槽。
///
/// 这个值会被写进内容根的 `.width(...)`（见 `diagnostic_panel`）：内容不再是
/// "由 `ScrollViewer` 解析出来的宽"，而是一个**确定值**——`Wrap` 的排布约束与最终
/// 宽度因此永远一致（本文件 `diag_row` 的注释里写了为什么这是不裁切的前提）。
fn diag_content_width(panel_w: f64) -> f64 {
    (panel_w - 2.0 * DIAG_PANEL_PAD - DIAG_SCROLLBAR_GUTTER).max(DIAG_CONTENT_MIN_W)
}
// ===================== 播放器区 / 控制条（由已删除的 `_old_player_window_ref.rs` 迁移而来）=====================
//
// 迁移范围（旧 → 新）：
//   fn player_area(4587-5203)            → fn player_area(&self, cx, data) -> View
//   fn control_bar(5396-5813)            → fn control_bar(&self, cx, data) -> View
//   fn quality_combo(5815-5869)          → fn quality_combo(...)
//   fn subtitle_combo(5873-5897)         → fn subtitle_button(...)
//                                          （2026-09-15 起：PiliPlus 形态的 CC
//                                           图标按钮 + 菜单，不再是 ComboBox）
//   fn style_slider_row(5899-5925)       → fn style_slider_row(...)
//   fn subtitle_style_panel(5927-6130)   → fn subtitle_style_panel(...)
//   fn color_picker_view(6132-6190)      → fn color_picker_view(...)
//   fn danmaku_style_panel(6192-6316)    → fn danmaku_style_panel(...)
//   fn danmaku_input_panel(7844-7895)    → fn danmaku_input_panel(...)
//
// 旧签名里的 `rendering: HookRef<Option<Rendering>>` 参数**直接忽略**：新版渲染
// 循环已由 `PlayerWindow::view()` 里的 `observe_surface` 承担（`SwapChainPanelEvent::Rendering`
// 在观察回调内联 tick Erika），不再由本函数持有渲染句柄。
//
// 旧 `swap_chain_panel().on_mounted(...)` / `.on_resize(...)` / `.on_unmounted(...)`
// 整套挂载/resize/卸载逻辑**已在 `PlayerWindow` 里实现**（见 `on_surface` /
// `on_surface_resize` / `ensure_player_created` / `ensure_surface_attached` /
// `view()` 里的 `observe_surface` /
// `use_effect_guard` / `use_effect("player-surface-detach")`），所以这里只构造
// `SwapChainPanel::new().element_ref(&self.surface)`，**不写**任何挂载/resize/
// unmounted 逻辑，也**不写** `use_effect`。

/// 进度条宽度首帧兜底值（DIP）。
///
/// `Slider::on_size_changed` 回调把滑块的**真实布局宽度（DIP）**写进
/// `PlayerWindow::slider_width`，自绘 tooltip 的 thumb 跟随定位与缓存条长度都
/// 按实际宽度换算（见 `control_bar` 里的 `slider_w`）。该回调在首帧布局完成前
/// 尚未到达，此常量只在那一帧兜底（进度条 cell 是 STAR 列，实际宽度通常 > 520）。
const SLIDER_W_EST: f64 = 520.0;

/// 结束推荐四格的内容总宽上限（DIP，不含外层面板 padding）。
///
/// 播放器区是 STAR 列自适应：宽度富余时（最大化 / 全屏）不封顶的话，`Grid` 的
/// 两个 STAR 列会一路摊开，每张卡被拉成横贯全屏的"长条"——封面被压成薄带、标题
/// 挤成一行，完全不像卡片。封顶后 2×2 田字格在任何窗口尺寸下都是同一个形状
/// （用户要求：全屏也保持完整四格，不要被拉成长条）。窄于上限时不生效
/// （`max_width` 只封顶不撑开），小窗口仍是两列自适应。
const ENDED_CARDS_MAX_W: f64 = 480.0;

impl PlayerWindow {
    /// 播放器区：SwapChainPanel + 封面/缓冲/结束叠加层 + 控制条 + 样式面板 +
    /// 发弹幕输入层（旧 `fn player_area(...) -> Grid`）。
    ///
    /// 固定结构（surface / overlay / control_bar / diag_float / style_panel /
    /// danmaku_input 六层始终存在）——overlay 元素类型在 Empty/Image/border 间
    /// 切换会触发 reactor 的 mirror 跟踪 bug（render fault：positional reconcile
    /// out of mirror bounds，破坏组件树 → cleanup 失效 → 关闭窗口仍在播）。
    /// 「诊断浮层默认关闭」因此不是"少挂一层"：`diag_float` 那层照样挂，只是
    /// 内容在 Button 与 `StackPanel::new().into()` 之间切（见下方 `diag_float_content`）。
    fn player_area(
        &self,
        cx: &mut ViewContext<Self>,
        data: &PlayerUiData,
        diag_summary: String,
        debug_overlay: bool,
    ) -> View {
        // 渲染期快照：旧实现从 HookRef/参数取，这里从组件字段与 `data` 取。
        let detail = match data.detail.as_ref() {
            Some(d) => d,
            // 详情未就绪（render_body 已为这一态提供黑底占位版式，不会走到这里）
            None => return StackPanel::new().into(),
        };
        let play_state = &self.play_state;
        // 全屏状态由 `control_bar` 自己从 `self.fullscreen` 读（旧签名把它当参数传
        // 进来，新版每个方法都能直读组件字段）
        let is_ended = self.ended;
        let ever_played = self.ever_played;
        let controls_visible = self.controls_visible;
        let switch_notice = self.switch_notice.clone();
        // ⚠️ `subtitle_style` / `danmaku_style` 的 clone **不能提到这里**：三个样式
        // 面板默认全关，而这两份是每拍必跑的无条件深拷贝（`DanmakuStyle` 里
        // `block_words: Vec<String>`，每条用户规则一个 String 分配）。它们只在
        // 对应分支里才被用到 → 下沉到分支内 clone（见下方 `style_panel_content`）。
        let is_playing = play_state.is_playing;
        // 封面 hover（视频未播放时鼠标悬停 → 显示居中播放按钮，同首页卡片效果；
        // 点击封面/按钮 = 播放/继续播放。暂停只能用控制条播放按钮——播放中不显示）。
        let cover_hover = self.cover_hover;

        // SwapChainPanel 类型化引用：只挂 `ElementRef`，**不做**挂载/resize/卸载
        //（那些由 `view()` 的 `observe_surface` + `use_effect_guard` +
        // `use_effect("player-surface-detach")` 与 `on_surface` / `on_surface_resize`
        // / `ensure_surface_attached` 承担）。
        // 不固定 960x540：播放器区是 Star 列自适应，固定尺寸在窗口缩放/最大化时
        // 会被窗口切割（部分画面溢出不可见）。改为填充播放器区域，`on_surface`
        // 收到实际尺寸 → `Player::resize` 同步缩放画面。
        let surface: View = SwapChainPanel::new()
            .element_ref(&self.surface)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .into();

        // 播放失败的可见原因：详情自带的 `play_error`（网络/风控/权限/登录）
        // 优先，其次是自己记下的 `open_error`（"没有 DASH 流""内核未创建"——
        // 这两条以前只进日志，用户只能对着黑屏封面发呆）。
        let play_fail_reason: Option<String> = detail
            .play_error
            .clone()
            .or_else(|| self.open_error.clone());
        let show_play_error = !is_playing && !ever_played && play_fail_reason.is_some();
        // 「首帧到达前」的封面底：**从未播放过**时铺封面，避免开流那几百 ms~数秒里
        // 只看到一块黑交换链（用户反馈的"点开先黑一下"正是它）。
        //
        // 用 `image_cache::display_uri`：封面若已在磁盘缓存（首页/相关视频卡片先
        // 下过就是常态）→ 直接给 `file://` **秒出**；未命中才回落网络 URL。
        // 已播放过（暂停 / 播放中缓冲）返回空——那时必须保留最后一帧，不能盖封面。
        let cover_backdrop = || -> View {
            if ever_played {
                return StackPanel::new().into();
            }
            Image::new()
                .source(crate::core::image_cache::display_uri(&detail.cover))
                .map(|img| {
                    // 只解码 720px 宽：整窗封面显示尺寸远小于源图，全尺寸解码
                    // 是几十 MB 的位图（旧实现 `.decode_width(720)` 同款优化）。
                    img.decode_width(720)
                        .stretch(Stretch::UniformToFill)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .vertical_alignment(VerticalAlignment::Stretch)
                        .into()
                })
                .unwrap_or_else(|_| StackPanel::new().into())
        };
        let overlay_content: View = if is_ended {
            // 播放结束推荐横幅：由 `ended_overlay` 实现（不在本文件范围）。点击
            // 推荐卡片 → `PlayerMsg::SetBvid`；「复位结束态」由 `switch_bvid` 内
            // 的 `ended = false` 承担（旧 `set_ended.call(false)` 的等价物）。
            self.ended_overlay(cx, data)
        } else if show_play_error {
            // 无播放地址：展示具体原因（网络/风控/权限/登录），比黑屏封面可操作。
            // 补上"重试"（走 `ReloadDetail` 重新拉详情，而不是复用可能已过期的
            // 直链——签名过期 / CDN 换源都只能靠重拉解决）。
            StackPanel::new()
                .spacing(12.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    text_block("无法播放").font_size(15.0).foreground(Color {
                            a: 255,
                            r: 0xFF,
                            g: 0xFF,
                            b: 0xFF,
                        }),
                    text_block(play_fail_reason.as_deref().unwrap_or("未获取到播放地址"))
                    .font_size(12.5)
                    .text_wrapping(TextWrapping::Wrap)
                    .foreground(Color {
                        a: 255,
                        r: 0xCC,
                        g: 0xCC,
                        b: 0xCC,
                    }),
                    Button::new()
                        .on_click(cx.message(PlayerMsg::ReloadDetail))
                        .content("重试"),
                )).into()
        } else if play_state.buffering {
            // 缓冲中：中央小转圈（PiliPlus 式克制反馈，不盖满屏文字）。缓冲
            // 进度由进度条缓存条实时体现；视频最后一帧保留（遮罩很淡，见下方）。
            // 「正在切换画质… / 网络较慢…」提示**不在这里渲染**：见下方
            // `overlay_content` 的提示浮层（旧实现把 notice 塞在本分支里，
            // 于是"播放中卡顿"的提示永远不显示——那时 buffering 是 false）。
            let rows: Vec<(String, View)> = vec![(
                "spinner".to_string(),
                ProgressRing::new()
                    .is_active(true)
                    .is_indeterminate(true)
                    .width(26.0)
                    .height(26.0)
                    .into(),
            )];
            let spinner: View = StackPanel::new()
                .spacing(10.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                // 旧 `vstack(rows)`：动态 Vec → `keyed_children`（key 用固定字面量，
                // 每帧稳定：spinner）；布局属性须在 `.keyed_children()` 之前施加
                // （它返回 `View`，`View` 上没有 `LayoutControl`）。
                .keyed_children(rows.into_iter().map(|(k, v)| KeyedView::new(k, v))).into();
            // **首次缓冲（从未播放）铺封面打底**：开流要等 CDN（实测 0.36~1.7s）
            // + 首帧上屏，此前只画一个圈 → 整块视频区是黑的（"点开先黑一下"）。
            // 播放中缓冲（已播放过）不铺封面：那会盖掉正在看的最后一帧，只叠转圈。
            Grid::new()
                .rows([GridLength::Star(1.0)])
                .columns([GridLength::Star(1.0)])
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .vertical_alignment(VerticalAlignment::Stretch)
                .children((cover_backdrop(), spinner))
                .into()
        } else if !is_playing {
            // 未播放：从未播放 → 封面；已播放过暂停 → 空（透出最后一帧）。
            // 两种都叠居中 hover 播放按钮（粉色圆环+白三角，同首页卡片）：
            // 点击封面/按钮 = 播放/继续播放。播放中不显示——暂停只能用控制条按钮。
            //
            // `Image::new().source(u)` 返回 `Result<Image>`（uri 非法即 Err →
            // 回退空视图），`.decode_width(720)` 限制解码宽度。
            let base: View = cover_backdrop();
            let cover_white = Color {
                a: 255,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            };
            // hover 播放按钮：真实 `Button`——`background` / `foreground` /
            // `padding` / `resource_overrides` 都在新版 `Button` 上，粉色圆环
            // 视觉由 WinUI 轻量样式资源覆盖表达（`ControlCornerRadius` 圆角 +
            // `ButtonBorderBrush` 粉色描边 + `ButtonBorderThemeThickness` 线宽，
            // 与 samples/lightweight_resources.rs 同款）。外层 `Border` 只负责
            // hover 淡入淡出（`opacity_transition` 是 Border 的能力）。
            let play_button: View = Border::new()
                .opacity(if cover_hover { 1.0 } else { 0.0 })
                .opacity_transition(Duration::from_millis(150))
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .content(
                    Button::new()
                        .background(Color {
                            a: 110,
                            r: 0xFB,
                            g: 0x72,
                            b: 0x99,
                        })
                        .foreground(cover_white)
                        .padding(Thickness::uniform(0.0))
                        .width(48.0)
                        .height(48.0)
                        .resource_overrides(
                            ResourceOverrides::new()
                                .set("ControlCornerRadius", CornerRadius::uniform(24.0))
                                .set("ButtonBorderBrush", kit::accent())
                                .set("ButtonBorderThemeThickness", Thickness::uniform(2.0)),
                        )
                        .on_click(cx.message(PlayerMsg::RequestPlay))
                        .content(
                            text_block("▶")
                                .font_size(16.0)
                                .horizontal_alignment(HorizontalAlignment::Center)
                                .vertical_alignment(VerticalAlignment::Center),
                        ),
                ).into();
            // 封面 hover 显隐 + 点击封面播放：点击走 `on_tapped`（Tapped 路由
            // 事件：按下与抬起都在本元素内才算点击，比 on_pointer_released 更贴合
            // "点一下"的语义）；hover 进入/离开用 `on_pointer_entered/exited`
            // 排队 `PlayerMsg::SetCoverHover`。指针事件挂在 `Border` 上（
            // `on_pointer_entered/exited` 只有 Border 等控件有，Grid 没有），
            // 外层 Border 同时承载这两类事件。
            Border::new()
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .vertical_alignment(VerticalAlignment::Stretch)
                .on_pointer_entered(
                    cx.callback(|_info: PointerEventInfo| PlayerMsg::SetCoverHover(true)),
                )
                .on_pointer_exited(
                    cx.callback(|_info: PointerEventInfo| PlayerMsg::SetCoverHover(false)),
                )
                .on_tapped(cx.message(PlayerMsg::RequestPlay))
                .content(
                    Grid::new()
                        .rows([GridLength::Star(1.0)])
                        .columns([GridLength::Star(1.0)])
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .vertical_alignment(VerticalAlignment::Stretch)
                        .children((base, play_button)),
                ).into()
        } else {
            StackPanel::new().into()
        };
        // —— 「网络较慢… / 正在切换画质… / 网速不足，自动降到…」提示浮层 ——
        //
        // **必须独立于 `play_state.buffering`**：这些提示全都发生在**播放中**
        // （`buffering == false`）——弱网卡顿时 policy 选择"降档"而不是"缓冲"，
        // 提示正是给用户解释"刚才为什么糊了一下"的唯一可见反馈。旧实现把 notice
        // 的渲染塞在 `else if play_state.buffering` 分支里，于是**该显示的时候
        // 永远不显示**（而 buffering 时反倒显示一条空转圈旁边的旧提示）。
        // 现在只要 notice 有值就浮在视频底部（胶囊 + 淡遮罩，不参与 hit test），
        // 与缓冲转圈、结束横幅等覆盖态互不排斥。
        let overlay_content: View = if let Some(notice) = switch_notice.as_deref() {
            let notice_el: View = Border::new()
                .background(Color {
                    a: 200,
                    r: 0x10,
                    g: 0x10,
                    b: 0x14,
                })
                .corner_radius(6.0)
                .padding(Thickness::new(12.0, 6.0, 12.0, 6.0))
                // 让开**两行**控制条（见 `CONTROL_BAR_CLEARANCE`）
                .margin(Thickness::new(0.0, 0.0, 0.0, CONTROL_BAR_CLEARANCE))
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Bottom)
                // 提示不该吃掉视频区的点击（点一下仍然要能暂停/播放）
                .is_hit_test_visible(false)
                .content(text_block(notice).font_size(13.0).foreground(Color {
                            a: 255,
                            r: 0xE8,
                            g: 0xE8,
                            b: 0xEC,
                }))
                .into();
            Grid::new()
                .rows([GridLength::Star(1.0)])
                .columns([GridLength::Star(1.0)])
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .vertical_alignment(VerticalAlignment::Stretch)
                .children((overlay_content, notice_el))
                .into()
        } else {
            overlay_content
        };
        let overlay: View = Border::new()
            .background(Color {
                // 缓冲时用很淡的遮罩（40 vs 结束/错误 160）：保留视频最后一帧可见，
                // 中央小转圈提示缓冲，进度条缓存条反映缓冲进度（PiliPlus 式）。
                a: if is_ended || show_play_error {
                    160
                } else if play_state.buffering {
                    40
                } else {
                    0
                },
                r: 0x10,
                g: 0x10,
                b: 0x14,
            })
            .corner_radius(8.0)
            .padding(if is_ended || play_state.buffering || show_play_error {
                20.0
            } else {
                0.0
            })
            // 鼠标交互：overlay 盖在 surface 上（透明背景 Border 也参与 hit test），
            // surface 收不到指针事件——这里才是视频区指针事件的接收者。
            // PiliPlus 桌面端逻辑：移动 → 显示 + 刷新交互时间戳（3s 静止自动隐藏）；
            // 离开视频区 → 延迟确认后隐藏（跨界到控制条不闪）。
            // 新版：`ensure_controls_hide_timer` / `schedule_controls_exit_delay`
            // 已由 `arm_controls`（1s 静止检查）+ `arm_one_shot` 的 200ms 离开
            // 延迟确认承担（update 里的 ControlsActivity / ControlsExit）。
            //
            // ⚠️ 这里**不能用 `cx.callback`**：它每次事件都排队一条消息，而
            // 有消息 → reactor 必重跑 `view()`（整棵树重建）。指针移动的事件
            // 频率是每帧数十次，等于把整窗重渲染挂在鼠标上。改普通闭包 +
            // 手动节流，见 `controls_ping_at` / `controls_visible_cell` 注释。
            .on_pointer_moved(controls_pointer_moved(
                cx.sender(),
                self.controls_ping_at.clone(),
                self.controls_visible_cell.clone(),
                self.controls_last_active_at.clone(),
            ))
            .on_pointer_exited(cx.callback(|_info: PointerEventInfo| PlayerMsg::ControlsExit))
            // 点击视频区 = 播放/暂停 toggle（用户要求"随便点一下随时暂停"）。
            // 渲染期不碰播放器内核（只读快照），按快照分流后排队消息：
            //   · 播放中 → `PlayerMsg::TogglePlay`（update 里 `p.pause()` 真正
            //     暂停，500ms 轮询随后读回内核状态，两边一致）；
            //   · 未播放/结束/错误 → `PlayerMsg::RequestPlay`（`maybe_open` 内部
            //     区分首次 open / 已 open 直接 play / Opening 中跳过）。
            // 缓冲中不响应点击（避免打断加载）；结束态 overlay 是推荐横幅，点卡片
            // 切视频会冒泡到这里——跳过。
            .on_pointer_released(cx.callback({
                let buffering = play_state.buffering;
                let playing = is_playing;
                move |_info: PointerEventInfo| {
                    if buffering || is_ended {
                        // 缓冲中不打断加载；结束态交给推荐卡片。回调类型是
                        // `Fn(PointerEventInfo) -> PlayerMsg`，这里用
                        // `ControlsActivity`：只刷新控制条交互时间，不改播放状态。
                        PlayerMsg::ControlsActivity
                    } else if playing {
                        PlayerMsg::TogglePlay
                    } else {
                        PlayerMsg::RequestPlay
                    }
                }
            }))
            // 不固定 960x540：播放器区是 Star 列自适应，固定尺寸会溢出被裁。
            // 改为填充播放器区，内容（结束横幅/缓冲提示/封面）在区内居中。
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .content(overlay_content).into();

        // 控制条本体 + 拖动/悬停时间气泡。**一次调用、两处摆放**：控制条进下面
        // 的 `control_bar_element`，气泡进视频区 Grid 的独立层（必须独立，否则被
        // 控制条裁掉——见 `control_bar` 文档）。
        let (control_bar_body, drag_tip) = self.control_bar(cx, data);

        // 控制条 + 弹幕输入条：PiliPlus 式浮层，悬浮在视频底部。
        // 显隐与视频区统一（PiliPlus 桌面端逻辑）：移动显示 + 3s 静止自动隐藏 +
        // 离开立即隐藏。is_ended 时始终显示。
        // 半透明黑底贴满视频区宽度（视频窄它也窄）。
        let control_bar_element: View = Border::new()
            .background(Color {
                a: 190,
                r: 0x10,
                g: 0x10,
                b: 0x14,
            })
            // 圆角与卡片/按钮一致（用户反馈"这些控件怎么都变成直角了"）：
            // 只圆上方两角——控制条贴视频区底边，下方圆角会露出缝隙。
            .corner_radius(CornerRadius::new(6.0, 6.0, 0.0, 0.0))
            .padding(Thickness::uniform(10.0))
            .opacity(if controls_visible || is_ended { 1.0 } else { 0.0 })
            // 悬浮在视频区底部、贴满宽度（定位属性须在 `.content()` 之前施加）
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Bottom)
            .opacity_transition(Duration::from_millis(200))
            // 控制条自身也是热点：移动 → 显示 + 刷新交互时间戳（与视频区共用
            // CONTROLS_LAST_ACTIVE_AT，跨界不闪烁）；离开 → 延迟确认后隐藏。
            // opacity 0 时 WinUI 不参与 hit test，鼠标点会穿透到 overlay 由视频区接管。
            // 指针移动同视频区：走节流版（见 `controls_pointer_moved`）。
            .on_pointer_moved(controls_pointer_moved(
                cx.sender(),
                self.controls_ping_at.clone(),
                self.controls_visible_cell.clone(),
                self.controls_last_active_at.clone(),
            ))
            .on_pointer_exited(cx.callback(|_info: PointerEventInfo| PlayerMsg::ControlsExit))
            .content(StackPanel::new().spacing(8.0).children((control_bar_body,))).into();

        // 样式面板层（第五层）：固定 border 容器 + 内容动态（overlay 同款防
        // mirror bug）。三个面板互斥显示：字幕"自定义颜色"子视图 > 弹幕样式 >
        // 字幕样式；都关时空（透明背景高度 0，不拦截视频区点击）。
        // 打开时在控制条上方（Bottom+margin 110px）展示。
        let style_panel_content: View = if self.color_picker_open {
            // clone 下沉到此分支（面板默认关，见上方 `player_area` 开头的说明）：
            // 每拍省掉 `block_words` 的全部 String 分配。
            let subtitle_style = self.subtitle_style.clone();
            self.color_picker_view(&subtitle_style, cx)
        } else if self.danmaku_style_open {
            let danmaku_style = self.danmaku_style.clone();
            self.danmaku_style_panel(&danmaku_style, cx)
        } else if self.style_open {
            // 旧：on_close = set_style_open(false)；
            //     on_open_color = { set_style_open(false); set_color_picker(true) }
            // 「打开调色板」由面板内按钮排 `SetColorPickerOpen(true)`，
            // `update` 里的互斥分支保证样式面板同时关闭。
            let subtitle_style = self.subtitle_style.clone();
            self.subtitle_style_panel(&subtitle_style, cx)
        } else {
            StackPanel::new().into()
        };
        let style_panel_layer: View = Border::new()
            .background(Color {
                a: 0,
                r: 0,
                g: 0,
                b: 0,
            })
            .horizontal_alignment(HorizontalAlignment::Right)
            .vertical_alignment(VerticalAlignment::Bottom)
            .margin(Thickness::new(0.0, 0.0, 12.0, 110.0))
            .content(style_panel_content).into();

        // 发弹幕输入弹窗层：控制条上方浮出输入框（仅开关打开时挂载，Enter 加速键
        // 随弹窗挂载/卸载——关闭时不拦截输入）。发送成功由外层 effect 收起
        //（新版：`send_danmaku` 内即清输入 + 收起弹窗）。
        let danmaku_input_layer: View = Border::new()
            .background(Color {
                a: 0,
                r: 0,
                g: 0,
                b: 0,
            })
            .horizontal_alignment(HorizontalAlignment::Right)
            .vertical_alignment(VerticalAlignment::Bottom)
            // 让开两行控制条（见 `CONTROL_BAR_CLEARANCE`），比过渡提示再高 8px
            // ——它自己还有一行输入框。
            .margin(Thickness::new(0.0, 0.0, 12.0, CONTROL_BAR_CLEARANCE + 8.0))
            .content(if self.danmaku_input_open {
                self.danmaku_input_panel(cx)
            } else {
                StackPanel::new().into()
            }).into();

        // 诊断小浮窗（旧 `diag_float: Button` 参数）：实时流状态摘要，点击展开
        // 大浮窗（`diagnostic_panel`）。叠在视频区**左上角**、控制条之上。
        // 摘要文本由 `render_body` 算好传进来（它已经算过 net/cache 等指标，
        // 不重复计算）；点击走 `PlayerMsg::SetDiagOpen`。
        //
        // 受「显示性能诊断浮层」门控（默认关）：关闭时只剩一个**没有背景的外层
        // 定位 Border**（画不出任何东西），小浮窗与它这条"点开大浮窗"的入口一起
        // 消失。**保留** `diag_open` 链路——开关打开后，小浮窗就是大浮窗的入口。
        //
        // 同样是外层固定元素类型 + 内层在 Button 与 `StackPanel::new().into()` 之间切换：
        // 元素类型切换会触发 reactor 的 mirror 跟踪 bug（见本函数文档注释）。
        let diag_float_content: View = if debug_overlay {
            Button::new()
                .style(ButtonStyle::Subtle)
                .on_click(cx.message(PlayerMsg::SetDiagOpen(!self.diag_open)))
                .content(diag_summary).into()
        } else {
            StackPanel::new().into()
        };
        let diag_float: View = Border::new()
            .margin(Thickness::uniform(8.0))
            .horizontal_alignment(HorizontalAlignment::Left)
            .vertical_alignment(VerticalAlignment::Top)
            .content(diag_float_content)
            .into();

        // 拖动/悬停时间气泡（**独立层**）：`control_bar` 把控制条本体与气泡一起
        // 返回，气泡必须摆到这里来。
        //
        // 为什么不能留在控制条内部（旧 bug）：带预览图时气泡高 `sprite_img_h + 34`
        // （大窗口 ≈ 310 DIP），而控制条只有约 100 DIP 高。放在控制条里就必然被
        // 裁 —— 用户反馈"被控制条截住了、没有弹出来显示"。这里 Bottom 对齐 +
        // 底部 margin 让开 `CONTROL_BAR_CLEARANCE`，底边贴住控制条上沿、图向上
        // 长高，与 `style_panel_layer` / `danmaku_input_layer` 同一套路。
        // 长高方向：气泡**底边**贴在控制条上沿，图片向上长高（Bottom 对齐 + 底部
        // margin 让开 `CONTROL_BAR_CLEARANCE`）。与 `style_panel_layer` /
        // `danmaku_input_layer` 同一套路，都是视频区 Grid 的直接子元素。
        let drag_tip_layer: View = drag_tip.into();

        // surface 固定结构（surface/overlay/control_bar/drag_tip/diag_float/
        // style_panel/danmaku_input 始终存在，不触发 mirror bug）。control_bar
        // 用 Bottom 对齐悬浮在视频底部，宽度 Stretch 贴满视频区。显式 Stretch 对齐
        // 防止 grid 默认 Auto 列把宽度收缩到内容宽。
        //
        // 层的**顺序即叠放次序**（后画的在上）：气泡必须在 `control_bar_element`
        // **之后**，否则控制条会盖住气泡底边。
        let surface_element = Grid::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .children((
                surface,
                overlay,
                control_bar_element,
                drag_tip_layer,
                diag_float,
                style_panel_layer,
                danmaku_input_layer,
            ));

        // 单行 grid rows/columns [Star]：视频区填满。外层也须 Star 列，否则
        // 内层 grid 按内容宽收缩，控制条不会占满视频宽度。
        // 分P 播放列表已移到侧栏"播放列表" Tab（playlist_panel）。
        // 行定位（`.grid_row(0)`）由调用点用 `positioned(..)` 的定位 Grid 施加。
        Grid::new()
            .rows([GridLength::Star(1.0)])
            .columns([GridLength::Star(1.0)])
            .children((surface_element,))
            .into()
    }

    /// 控制条全体控件（按钮 + 下拉框）的圆角，单位 DIP。
    ///
    /// **第一级**：同一排里的**每一个**控件都必须取这个值——按钮、下拉框、以及
    /// 面板里的按钮（它们与这一排是同一套"按钮"语言）。
    ///
    /// 抽成常量是为了让**两条机制不同**的路径不可能漂移——它们必须同值。
    const CONTROL_RADIUS_PX: f64 = 6.0;

    /// 浮层底板（字幕样式面板 / 调色板 / 弹幕样式面板）的圆角，单位 DIP。
    ///
    /// **第二级**：底板是"面板容器"，不是"排在一排里的控件"，比控件大一档才不
    /// 至于像一颗被拉长的按钮；10 也大于卡片（8px），让浮层明确"浮在卡片之上"。
    /// 控制条那一排**只有** [`Self::CONTROL_RADIUS_PX`] 这一档——分级只在这里。
    const PANEL_RADIUS_PX: f64 = 10.0;

    /// 进度条上"已缓冲"细条的圆角，单位 DIP。
    ///
    /// **第三级**，但**不是控件档**：它是 4px 高的指示条，半径不能超过高度的一半，
    /// 否则圆角把条吃掉、看起来像断成两截。2px 正好是"两端半圆"的胶囊。
    /// 与 [`Self::CONTROL_RADIUS_PX`] 同屏但不同类，所以不复用 6px。
    const BUFFER_BAR_RADIUS_PX: f64 = 2.0;

    /// 把 `ControlCornerRadius` 写进控件**自己的**资源字典（与 `.corner_radius()` 配对）。
    ///
    /// 取 6px 的理由：WinUI 默认的 4px 在一整排按钮上看起来接近直角，与卡片
    /// （8px）/ 头像（50%）/ 浮层底板（10px）风格割裂（用户原话："这些控件怎么
    /// 都变成直角了，而其他的控件则是圆角"）；8px 又太圆——控制条按钮是**紧凑
    /// 行高**（模板自带 `MinHeight = 32`），8px 在 32px 高的按钮上已接近胶囊，
    /// 与同一行的进度条手柄对不上。6px 是"看得出圆角、又不失方形"的一档。
    ///
    /// **依据是 WinUI 自己的 `generic.xaml`（本机可读，非推测）**：
    /// `%USERPROFILE%\.nuget\packages\microsoft.windowsappsdk.winui\2.3.6\lib\
    /// net6.0-windows10.0.17763.0\Microsoft.WinUI\Themes\generic.xaml`
    /// （这个 workspace 钉的 WindowsAppSDK 2.4.0 依赖的 WinUI 2.3.6；
    /// `crates/tools/reactor/src/winui.toml` 里记的就是这个路径）——
    /// - `:2345` / `:5142` / `:7957`（三套主题字典各一份）
    ///   `<CornerRadius x:Key="ControlCornerRadius">4,4,4,4</CornerRadius>`；
    /// - `:27623` `DefaultButtonStyle`（`TargetType="Button"`）：
    ///   `<Setter Property="CornerRadius" Value="{ThemeResource ControlCornerRadius}" />`，
    ///   模板里 `ContentPresenter ... CornerRadius="{TemplateBinding CornerRadius}"`；
    /// - `:34587` `DefaultComboBoxStyle`：同一个 Setter 写法。
    ///
    /// 于是有**两条都生效**的路径（不要以为其中一条是装饰）：
    /// 1. `.corner_radius(..)` —— 写控件自己的 `Control.CornerRadius` DP。reactor 的
    ///    `Button` / `ComboBox` / `ToggleButton` / `Slider` 都有该字段
    ///    （`windows-rs/crates/libs/reactor/src/generated.rs`），native 侧落到
    ///    `IControl::SetCornerRadius`（`native/winui/generated.rs` 的
    ///    `PropertyId::{Button,ComboBox,ToggleButton,Slider}CornerRadius` 分支）。
    ///    **元素级赋值优先级高于 Style setter** → 它直接赢过上面那条 Setter。
    /// 2. `resource_overrides(Self::control_corner())`（本函数）—— 把同名键写进
    ///    该控件的 `FrameworkElement.Resources`。路径已核到 native：
    ///    `native/winui/mod.rs:564` 的 `is_resource_overrides_property` 把
    ///    `ButtonResources` / `ComboBoxResources` / `ToggleButtonResources` /
    ///    `SliderResources` 等列进白名单，写属性时**先**走
    ///    `WinUiRuntime::set_resource_overrides`（`mod.rs:2951-2957`），不会被生成的
    ///    `Err(UnsupportedKind)` 分支拦下——那张 `UnsupportedKind` 只是给
    ///    `FrameworkElement.Resources` 这种"没有 setter 的属性"留的生成器兜底。
    ///    于是 `{ThemeResource ControlCornerRadius}` 的求值结果同样变成 6。
    ///
    /// 两条一起写不是冗余：第 1 条管**控件自身**（模板里 `TemplateBinding` 的那份），
    /// 第 2 条管**模板里按资源键取值的那些元素**（`ComboBox` 下拉弹出的
    /// `ComboBoxItem`、`Slider` 的 `FocusBorder` 等，它们的 `ThemeResource` 查找会
    /// 沿父链落到这个字典上）。只写一条都会留下"一部分圆、一部分方"。
    ///
    /// ⚠️ 全局注入不可用：`App::theme_resources` 写入的**应用级**
    /// `ControlCornerRadius` 已因启动即崩被停用（`SerializeEffectDescription
    /// → MsgBlobCreateShared → CoreUICallSend`，`HRESULT 0x80040111`，见
    /// `src/app.rs::run` 的长注释）。停用后任何**没有**显式设圆角的控件都会吃到
    /// 模板默认的 **4px**（上面第一条依据），这正是"同一排里有的圆有的方"的来源。
    /// 所以每个控件都要走上面两条路径，不能指望全局。
    ///
    /// 音量 `Slider` **不参与**这一档（本轮不动）：它的模板是
    /// `:31925` `DefaultSliderStyle` = `<Setter Property="CornerRadius"
    /// Value="{ThemeResource SliderTrackCornerRadius}" />`，而
    /// `:31917` `<CornerRadius x:Key="SliderTrackCornerRadius">2</CornerRadius>`、
    /// `:31918` `SliderThumbCornerRadius = 10`；轨道矩形
    /// （`Rectangle#HorizontalTrackRect` / `#HorizontalDecreaseRect`）用
    /// `{Binding CornerRadius, RelativeSource={RelativeSource TemplatedParent}}` 读它。
    /// 也就是说：**给 `Slider` 设 `corner_radius(6)` 动的是轨道**（不是焦点框），
    /// 会换掉滑块自身的既有视觉语言（2px 扁轨道）——所以本轮只统一"按钮类"控件，
    /// 滑块保持原样。早期版本这里写的"Slider 的元素级覆盖无效、是库侧限制"对
    /// `corner_radius()` **不成立**，已删。
    fn control_corner() -> ResourceOverrides {
        ResourceOverrides::new().set(
            "ControlCornerRadius",
            CornerRadius::uniform(Self::CONTROL_RADIUS_PX),
        )
    }

    /// 面板按钮（样式面板 / 调色板 / 弹幕样式 / 发弹幕输入框）的统一圆角与内边距。
    ///
    /// 与那一排控制条按钮**取同一档** [`Self::CONTROL_RADIUS_PX`]：这些按钮虽然
    /// 不在控制条上，但它们是同一种"按钮"语言，用户在同一屏里同时看得到两者
    /// （面板就浮在控制条上方）。此前它们**一个都没设圆角** → 停在
    /// `DefaultButtonStyle` 的 `{ThemeResource ControlCornerRadius}` = 4px，
    /// 与 6px 的控制条割裂（用户看到的"直角"里，有一批就是它们）。
    ///
    /// 两条路径都保留，理由见 [`Self::control_corner`]：元素级管控件自身、
    /// 资源覆盖管模板里按资源键取值的元素。
    fn panel_button(btn: Button) -> Button {
        btn.corner_radius(CornerRadius::uniform(Self::CONTROL_RADIUS_PX))
            .resource_overrides(Self::control_corner())
            .padding(Thickness::xy(12.0, 6.0))
    }

    /// （旧 `fn control_bar(...) -> Element`）。
    /// 控制条 + **拖动/悬停时间气泡**（后者是独立元素，见 [`PlayerWindow::player_area`]）。
    ///
    /// 返回 tuple 而不是只返回控制条：气泡必须**挂在控制条之外的独立层**（原因见
    /// `drag_tip` 处的完整说明——放控制条内部会被它约 100 DIP 的高度截掉），
    /// 但它依赖控制条这一帧算出来的 `slider_w` / `tip_ms` / 预览帧，不能搬去
    /// 另一处重新算。返回 tuple 是"数据在本处算、元素到上层去摆"的最直接做法。
    fn control_bar(&self, cx: &mut ViewContext<Self>, data: &PlayerUiData) -> (View, View) {
        // [临时诊断] 确认控制栏是否真的被渲染、以及可见性状态。
        {
            static CB_LOGGED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !CB_LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                diag_log(&format!(
                    "[cb] control_bar 首次渲染 detail={} controls_visible={} fullscreen={} panel_hidden={}",
                    data.detail.is_some(),
                    self.controls_visible,
                    self.fullscreen,
                    self.panel_is_hidden()
                ));
            }
        }

        // 渲染期快照：旧实现的 `*_ref.borrow()` 全部换成组件字段直读。
        let is_playing = self.play_state.is_playing;
        let rate = self.play_state.rate;
        let volume = self.play_state.volume;
        let danmaku_on = self.play_state.danmaku_on;
        // —— 进度条声明值必须"跟手" ——
        //
        // `SliderValue` 是**受控属性**（`native/winui/generated.rs` 里
        // `SliderValue → SliderValueChanged` 是 Normalized 受控反馈）：声明值
        // 与原生当前值不一致时，下一次 reconcile 必然把滑块**拨回声明值**。
        // 而 `self.play_state.position` 只在 500ms 的 `poll_tick` 里更新 ——
        // 用户拖拽期间它最多落后半秒，于是每次拖拽触发的重渲染都会把滑块拨回
        // 旧位置（"拖不动 / 来回弹"的根因之一）。
        //
        // 拖拽窗口内（`last_value_at` 的 1200ms 约定，与 poll 的 dragging 判据
        // 同源）改用用户当前拖到的位置作为声明值，让声明值与原生值一致。
        let position = if now_ms().saturating_sub(self.last_value_at.get()) < 1200 {
            self.last_shown_pos.get() as f64 / 1000.0
        } else {
            self.play_state.position
        };
        let duration = self.play_state.duration;
        let is_fullscreen = self.fullscreen;
        // 铺满态的按钮态：全屏时侧栏本来就收起，所以按钮显示为"已收起"
        //（`|| fullscreen`），否则会出现"侧栏明明收着、按钮却显示未按下"。
        let is_panel_collapsed = self.panel_is_hidden();
        let buffered_secs = data.buffered_secs;
        let auto_qn = self.auto_qn.get();
        let detail = match data.detail.as_ref() {
            Some(d) => d,
            // 详情未就绪 → 没有控制条可摆。**返回 tuple 的两个空位**（不是
            // `StackPanel::new().into()`）：签名已改成 `(控制条, 气泡)`，只返回一个值会
            // 静默变成"少一个元素"而不是编译错误。
            None => return (StackPanel::new().into(), StackPanel::new().into()),
        };
        // 字幕：轨道列表 + 当前选中索引（0=关闭；1..=轨道第 idx-1 项）。
        // 控制条每帧重渲染：渲染期取一次快照。
        //
        // **持锁借用而非整表克隆**：`SubtitleTrackModel` 每项带 `lan`/`lan_doc`/
        // `url` 三个 `String`（`url` 是签名直链，几百字节），而下方只用到
        // `.len()` 与 `&[SubtitleTrackModel]` 切片签名 —— 克隆出来的表一次都没被
        // 改过。控制条每秒至少重建 5 拍（500ms 轮询×2 + 1s FPS + 1s SetDiagNet
        // + 1s ControlsTick），多轨视频就是每拍 3N 次堆分配。
        let subtitle_guard = self.subtitle_tracks.lock().unwrap();
        let subtitle_list: &[SubtitleTrackModel] = &subtitle_guard;
        let subtitle_current = self.subtitle_idx.get();
        // 面板互斥开关的当前值（渲染期快照，回调里不能借用 self）。
        let style_open = self.style_open;
        let danmaku_style_open = self.danmaku_style_open;
        let danmaku_input_open = self.danmaku_input_open;
        // 按钮 set_play 用函数式更新（Updater），基于最新状态改单字段——
        // 新版改为排队 `PlayerMsg::TogglePlay` / `RequestPlay`，由 update 落状态。
        // （`TogglePlay` 在 update 里直接 `p.pause()` / `p.play()` 改内核，
        //  并回写 `SetPlaying` 做乐观反馈。）

        // 时长未知（`duration <= 0`）时**必须显示 `--:--`，不能显示 `0:00`**。
        //
        // 实测事故（2026-10-04，用户截图）：某个视频内核全程报 `dur=0`，于是这里
        // 渲染出 `0:37 / 0:00` —— 左边 37 秒、右边 0 秒，**两个数字自相矛盾**，
        // 而进度条同时被顶到最右（见下方 `slider_elem` 的 `maximum`）。用户完全
        // 无法判断是"视频只有 0 秒"还是"程序坏了"。
        //
        // `--:--` 是播放器界面的通用约定（YouTube / B 站网页版都这么显示），
        // 明确表达"还不知道"，而不是谎报一个 0。
        let pos_text = if duration > 0.0 {
            format!(
                "{} / {}",
                fmt_duration(position as u64),
                fmt_duration(duration as u64)
            )
        } else {
            format!("{} / --:--", fmt_duration(position as u64))
        };

        // 进度条 cell：
        // - 宽度：`Slider::on_size_changed` 回调给出**真实布局宽度（DIP）**
        //   （见下方 `slider_elem` 的 `.on_size_changed(..)`），tooltip 定位与
        //   缓存条长度都按它换算，首帧回调未到才用 `SLIDER_W_EST` 兜底。
        // - 原生 thumb tooltip：`.is_thumb_tool_tip_enabled(false)` 关掉（裸秒数
        //   "1234"），改用自绘 `drag_tip` 显示时间点。
        // - hover：`Slider` 本身没有指针事件，在 cell 外包一层 `Border` 挂
        //   `on_pointer_entered/exited`（指针事件随子元素冒泡上来），进入/离开
        //   排队 `PlayerMsg::SetSliderHover` → 指针停在进度条上也显示 tooltip
        //   （旧实现是滑块局部 `hovering` 状态，语义一致）。
        let dragging_tip = now_ms().saturating_sub(self.last_value_at.get()) < 600;
        // 进度条实际宽度（DIP）：`Slider::on_size_changed` 回调实测（见下方
        // slider_elem 的 `.on_size_changed(..)`），首帧尚未回调时退回兜底常量。
        // **提前到 tip_ms 之前**：hover 换算（"鼠标放哪指哪"）需要它。
        let slider_w: f64 = {
            let w = self.slider_width.get();
            if w > 1.0 { w } else { SLIDER_W_EST }
        };
        // tooltip 时刻：拖拽中 = 用户正在拖的位置（on_value_changed 更新）；
        // 仅 hover（未拖拽）= 指针所在位置换算（`x / 宽度 × 时长`——任务 ② 的
        // hover 跟随）；都没有 = 当前播放位置（`last_shown_pos`，poll 每 500ms 更新）。
        let tip_ms = if dragging_tip {
            self.drag_tip_ms as u64
        } else if self.slider_hover {
            hover_secs_at(self.slider_hover_pos.unwrap_or(0.0), slider_w, duration)
            .map(|s| (s * 1000.0) as u64)
            .unwrap_or(self.last_shown_pos.get())
        } else {
            self.last_shown_pos.get()
        };
        let show_drag_tip = dragging_tip || self.slider_hover;
        // thumb 中心 x（DIP）= value/max × 进度条宽度。Slider 轨道自带
        // 左右内边距，thumb 起点略偏，近似定位已够用。TIP_W 是 tooltip
        // 估算宽度（文本+padding），clamp 防 tooltip 越出进度条边界。
        let ratio = if duration > 1.0 {
            ((tip_ms as f64) / (duration * 1000.0)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        const TIP_W: f64 = 52.0;
        let thumb_x = ratio * slider_w;
        let tip_left = (thumb_x - TIP_W / 2.0).clamp(0.0, slider_w.max(TIP_W) - TIP_W);
        // 诊断：tooltip 时刻与定位。**必须节流**：本函数每次重渲染都跑，
        // `show_drag_tip` 期间（拖拽中 / 指针悬停）逐帧 `format!` + 投递日志
        // 通道是渲染热路径上的真实开销（旧实现无任何门控）。降成 1s 一条：
        // 拖拽这几百毫秒内的重复采样没有增量信息，排查所需的数据仍在。
        if show_drag_tip {
            static LAST_DRAGTIP_LOG_AT: AtomicU64 = AtomicU64::new(0);
            let tip_now = now_ms();
            if tip_now.saturating_sub(LAST_DRAGTIP_LOG_AT.load(Ordering::Relaxed)) >= 1_000 {
                LAST_DRAGTIP_LOG_AT.store(tip_now, Ordering::Relaxed);
                diag(format!(
                    "[dragtip] tip_ms={tip_ms} dur_ms={} ratio={ratio:.3} slider_w={slider_w:.1} tip_left={tip_left:.1}",
                    (duration * 1000.0) as u64
                ));
            }
        }
        // ── 画面预览（任务 ②）──
        // 预览帧的显示高度：上限 = 视频区高度的 46%，下限 60 DIP。
        //
        // **为什么从 40% 提到 46%**（用户反馈"预览图能不能大一点、看得更清楚"）：
        // 尺寸这一项此前被两个约束夹住——
        //   ① 解码耗时：整页 JPEG 解码是纯 CPU 热点，Debug 构建下 1000~1900ms，
        //      预览图永远追不上指针；
        //   ② 单格分辨率：`core::sprite` 原来把整页压到 2400×1350（单格 240×135），
        //      显示到 498 DIP 宽就是 2.07 倍拉伸，本身就发糊。
        // ① 已解除：给 `image` / `zune-jpeg` 依赖栈在 dev profile 开 `opt-level = 3`
        // （见 `Cargo.toml`）后，实测解码+切片 2400×1350 只要 **16~32ms**、
        // 3200×1800 只要 **28~45ms**（`probe_live_sprite_pipeline` 可复现）。
        // ② 同步放开：单格 240×135 → **320×180**（`SPRITE_MAX_PAGE_*`）。
        // 两项一起算：线性细节 = 1.15（显示变大）× 1.33（源分辨率）≈ **1.53 倍**。
        //
        // 上限不再往上调的原因：再大就逼近 1:1 源分辨率，继续放大只剩拉伸；
        // 而 46% 已经让气泡占到视频区将近一半高度，再大会盖住画面本身。
        // 宽度按雪碧图单格宽高比等比（源 16:9）。
        let sprite_img_h = (27.0 * self.surface_scale.get() as f64)
            .clamp(60.0, 60.0f64.max(self.surface_size.get().1 * 0.46));
        // 当前目标帧：LRU 命中才出图；未命中（后台解码在飞 / 失败 / 无计划）
        // → `None`，气泡保持纯时间文字（**解码请求只发生在 update，渲染期只读**）。
        let sprite_img_view: Option<View> = (|| {
            if !show_drag_tip {
                return None;
            }
            let plan = self.sprite_plan.as_ref()?;
            let (frame, page, _x, _y) = sprite_target(Some(plan.as_ref()), tip_ms as f64 / 1000.0)?;
            let png = self
                .sprite_frames
                .try_borrow_mut() // 渲染期借 mut 用 try：失败（理论不可达）降级纯文字
                .ok()?
                .get((page, frame))?;
            let ratio = if plan.img_y_size > 0 {
                plan.img_x_size as f64 / plan.img_y_size as f64
            } else {
                16.0 / 9.0
            };
            let w = (sprite_img_h * ratio).max(1.0);
            Some(
                Border::new()
                    .corner_radius(CornerRadius::uniform(4.0))
                    .background(Color {
                        a: 255,
                        r: 0x10,
                        g: 0x10,
                        b: 0x14,
                    })
                    .width(w)
                    .height(sprite_img_h)
                    .content(
                        Image::new()
                            .source_data(EncodedImage::new(png))
                            .stretch(Stretch::UniformToFill)
                            // WinUI 侧解码结果回执。这是**唯一**能区分
                            // "reactor 把字节交给 WinUI 了但 WinUI 解不出来" 与
                            // "reactor 根本没交给 WinUI" 的信号 —— 字节在 Rust
                            // 侧解成功（`slice_sprite_frames` 有 diag）并不代表
                            // WinUI 也能解（WinUI 有自己的一套格式支持）。
                            //
                            // 事件回调是**全局**的（不带 rpid），所以日志里不带
                            // 格号；要定位具体哪一格失败，靠时间戳与相邻的
                            // 「拖动 t=… → 格#N」对照。
                            .on_opened(|| {
                                diag("[viewpoint] WinUI 解码成功 → 预览图已上屏");
                            })
                            .on_failed(|| {
                                diag(
                                    "[viewpoint] WinUI 解码失败 → 预览图空白（Rust 侧已解成功，\
                                     说明是 WinUI 不认这份字节）",
                                );
                            }),
                    )
                    .into(),
            )
        })();
        // 气泡总高（带图 = 图片高 + 文字/内边距余量；纯时间 = 旧值 40）。
        //
        // ⚠️ 这个值**不再用作负 top margin**（旧做法，见 `drag_tip` 处的说明）。
        // 现在只写进诊断日志，用来和"预览图实际多高 / 有没有被裁"对照；真正决定
        // 位置的是气泡自身的 `VerticalAlignment::Bottom` + 底部 margin（底边贴着
        // 控制条上沿，图自然向上长高，不经过任何中间容器）。
        //
        // 算在 `sprite_img_view` 之后、诊断日志之前 —— 日志要用它。
        let tip_up = drag_tip_up(if sprite_img_view.is_some() {
            Some(sprite_img_h)
        } else {
            None
        });
        // [viewpoint] 诊断：目标格 / LRU 命中 / 解码耗时 / 气泡高度。
        // **节流同 [dragtip]（1s 一条）**：渲染热路径上不逐帧 format!。
        if show_drag_tip && self.sprite_plan.is_some() {
            static LAST_SPRITE_VIEW_LOG_AT: AtomicU64 = AtomicU64::new(0);
            let tip_now = now_ms();
            if tip_now.saturating_sub(LAST_SPRITE_VIEW_LOG_AT.load(Ordering::Relaxed)) >= 1_000 {
                LAST_SPRITE_VIEW_LOG_AT.store(tip_now, Ordering::Relaxed);
                if let Some((frame, page, _, _)) =
                    sprite_target(self.sprite_plan.as_deref(), tip_ms as f64 / 1000.0)
                {
                    let hit = self
                        .sprite_frames
                        .try_borrow_mut()
                        .ok()
                        .map(|mut c| c.get((page, frame)).is_some())
                        .unwrap_or(false);
                    let decode_ms = self
                        .sprite_decode_started_at
                        .map(|t| tip_now.saturating_sub(t))
                        .unwrap_or(0);
                    diag(format!(
                        "[viewpoint] 拖动 t={:.1}s → 格#{} (图#{}) · LRU命中={} · 解码{}ms · 气泡高{} · 图高{}",
                        tip_ms as f64 / 1000.0,
                        frame,
                        page,
                        hit,
                        decode_ms,
                        tip_up,
                        if sprite_img_view.is_some() {
                            format!("{sprite_img_h}")
                        } else {
                            "无".to_string()
                        }
                    ));
                }
            }
        }
        let drag_tip: View = Border::new()
            .background(Color {
                a: 210,
                r: 0x10,
                g: 0x10,
                b: 0x14,
            })
            // 与控制条同一档（6px）：它是控制条区域里的浮层，与同一屏的按钮/下拉
            // 框同语言。旧值 4px 在 24px 高的气泡上几乎看不出圆角，也是"有的圆
            // 有的方"的一处来源。
            .corner_radius(Self::CONTROL_RADIUS_PX)
            .padding(Thickness::uniform(6.0))
            .opacity(if show_drag_tip { 1.0 } else { 0.0 })
            .opacity_transition(Duration::from_millis(120))
            // 定位（**这是本轮修复的核心**）：
            //
            // 旧实现是 `margin(top = -tip_up)` + `Top` 对齐，把气泡从 34 DIP 高的
            // 进度条 cell 里往上顶。带预览图时它比 cell 高 8~9 倍，溢出的部分要
            // 穿过 `slider_cell` → 控制条内层 `StackPanel` → 控制条 `Border`
            // （Bottom 对齐、自高约 100 DIP）才到视频区 —— 用户反馈"被控制条
            // 截住了 / 没有弹出来显示"，就是这条链上有一环裁掉了溢出部分。
            //
            // 现在改为：**气泡是独立层**（由 `player_area` 摆进视频区 Grid），
            // 自身 `Bottom` 对齐 + 底部 margin 让开控制条高度。底边固定在控制条
            // 上沿，图片向上长高——没有任何中间容器参与，物理上不可能被截。
            //
            // 左边距加 `CONTROL_BAR_H_PADDING`：旧 `tip_left` 是相对**进度条**
            // 起点的，而进度条在控制条内缩了 10 DIP（控制条 `padding`），而现在
            // 气泡的坐标原点变成了**视频区左边缘**。不加这 10 DIP 会整体左偏。
            .margin(Thickness::new(
                tip_left + CONTROL_BAR_H_PADDING,
                0.0,
                0.0,
                CONTROL_BAR_CLEARANCE,
            ))
            .horizontal_alignment(HorizontalAlignment::Left)
            .vertical_alignment(VerticalAlignment::Bottom)
            .content({
                // tip_ms 是毫秒，jiff 版 fmt_duration_ms 直接吃毫秒——
                // 单位错误从源头消除（手写 /1000 转秒曾把 188000ms 显示成 52 小时）
                let time_text = text_block(fmt_duration_ms(tip_ms))
                    .font_size(11.0)
                    .foreground(Color {
                        a: 255,
                        r: 0xFF,
                        g: 0xFF,
                        b: 0xFF,
                    });
                if let Some(img) = sprite_img_view {
                    // 有帧可显示：预览图在上、时间文字在下（垂直排布）
                    // 两个分支都写 `.into()` 会让目标类型无从推断（E0283）→ 明确一侧。
                    View::from(
                        StackPanel::new()
                            .orientation(Orientation::Vertical)
                            .spacing(4.0)
                            .children((img, time_text)),
                    )
                } else {
                    // 无帧可显示（无计划 / 未命中 / 解码中 / 失败）：纯时间文字
                    time_text.into()
                }
            }).into();
        // 进度条宽度实测：`Slider::on_size_changed` 现在带**新的布局宽度（DIP）**
        // 作为载荷（windows-reactor 本轮补上了这个载荷，见其 `SliderEvents::on_size_changed`
        // 与原生 `SliderSizeChanged` 的说明）——旧实现正是靠它把自绘 tooltip
        // 精确定位到 thumb 上方、并按实际宽度画缓存条。写进 `Rc<Cell>`（回调是
        // `Fn`，只能共享访问），下次渲染读它。
        let slider_w_cell = self.slider_width.clone();
        // 进度条的两个回调是 `'static` 闭包（捕获不了 `&self`），拖拽锚点必须
        // clone 成 `Rc<Cell>` 句柄带进去 —— 同时它们也是**每窗口一份**的
        //（进程级 static 会让两个窗口互相串台、对另一个窗口执行 seek）。
        let v_last_value_at = self.last_value_at.clone();
        let v_last_shown_pos = self.last_shown_pos.clone();
        let v_drag_active = self.drag_active.clone();
        let v_last_prog_update_at = self.last_prog_update_at.clone();
        let v_last_prog_value = self.last_prog_value.clone();
        let slider_elem: View = Slider::new()
            .value(if duration > 0.0 { position } else { 0.0 })
            .minimum(0.0)
            .maximum(duration.max(1.0))
            .step_frequency(1.0)
            // 禁用原生 thumb tooltip（裸秒数"1234"），由自绘 drag_tip 显示时间点
            .is_thumb_tool_tip_enabled(false)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .on_size_changed(cx.callback(move |w: f64| {
                slider_w_cell.set(w);
                // 宽度变化本身不改其它状态；tooltip 位置在下一次渲染读新宽度。
                PlayerMsg::Noop
            }))
            .on_value_changed(cx.callback(move |v: f64| {
                let now_ms = now_ms();
                let v_ms = (v * 1000.0) as u64;
                // 程序刷新识别：时间近 或 值与轮询刚下发的目标值一致。
                // 全屏渲染卡顿致 reconciler 应用 Slider.Value 延迟
                // >250ms 时，时间戳判定失效、轮询刷新被误判为用户
                // 拖拽 → 刷新 `last_value_at` → auto-hide 的 dragging
                // 恒真 → 控制条播放中永不隐藏。值匹配免疫延迟。
                let recent_prog =
                    now_ms.saturating_sub(v_last_prog_update_at.get()) < 250;
                // **值匹配必须是精确相等，不能开 ±500ms 窗口。**
                //
                // 旧实现用 `abs_diff < 500` 当"宽容窗口"，而 `last_prog_value`
                // 会在**每次** poll 写值时刷新（播放中每 500ms 重新武装一次）、
                // 且 `step_frequency(1.0)` 让点击落点恒为整秒 —— 于是播放中
                // **单击进度条**只产生一次 ValueChanged，落点必然在"当前位置
                // ±0.5s"以内，被判成程序刷新直接丢弃：滑杆随即被拨回，用户感受
                // 是"点了没反应 / 第一下拖不动，再拖才行"。
                // 收窄成精确相等后，只有"值恰好等于本次下发的声明值"才算程序刷新；
                // 停顿 >250ms 的延迟应用仍由 `recent_prog` 兜住。
                let matches_prog = v_ms == v_last_prog_value.get();
                // **消费即失效**：一次程序写值最多只能吞掉一次 ValueChanged。
                //
                // `last_prog_value` 只在 poll 真正写值时刷新，而来回拨动的
                // ValueChanged 由 reconciler 异步应用、可能重复上报同值。
                // 判定命中后立刻写 `u64::MAX`（不可能是任何真实位置）：这一次
                // 回调仍被当成程序刷新（语义不变），但同一个值再也匹配不上——
                // 用户紧接着在同一位置开始的拖拽一律按用户输入处理。
                if matches_prog {
                    v_last_prog_value.set(u64::MAX);
                }
                if recent_prog || matches_prog {
                    // 程序刷新（轮询写值触发的 ValueChanged）：什么都不做，
                    // 返回 `PlayerMsg::Noop`——update 对它不做任何事，语义与旧
                    // 实现的 `return` 完全一致（关键是**绝不能**顺手发一条会触发
                    // 重渲染的消息：程序刷新每个 UI 帧都会来一次）。
                    return PlayerMsg::Noop;
                }
                // ⚠️ 这条日志**必须节流**（2026-10-24 性能专项补）：上面已经把
                // "程序刷新"提前 return 了，所以走到这里的**必然全是真实用户拖动**
                // ——拖得越顺、这条日志打得越密（每秒数十条）。而它每条都是一次
                // `format!` + 一次 channel 投递 + 写线程一次 write+flush，正好插在
                // "拖进度条"这条最讲究跟手性的输入链路上。与同文件 [dragtip] 一致
                // 降到 1s 一条：拖拽过程本身有 tooltip/预览图佐证，重复采样无增量。
                {
                    static LAST_DRAG_LOG_AT: AtomicU64 = AtomicU64::new(0);
                    // 注意：不要叫 `now`——外层已有同名局部变量（`now_ms` 的值），
                    // 遮蔽后 `now_ms()` 会被解析成对 u64 的调用（E0618）。
                    let drag_at = now_ms;
                    if drag_at.saturating_sub(LAST_DRAG_LOG_AT.load(Ordering::Relaxed)) >= 1_000 {
                        LAST_DRAG_LOG_AT.store(drag_at, Ordering::Relaxed);
                        diag(format!(
                            "[drag] v={v:.2}s v_ms={v_ms} recent_prog={recent_prog} matches_prog={matches_prog}"
                        ));
                    }
                }
                v_last_shown_pos.set(v_ms);
                v_last_value_at.set(now_ms);
                v_drag_active.set(true);
                // 更新拖拽 tooltip 显示位置（时间点）
                PlayerMsg::SetDragTip(v_ms as u32)
            }))
            .into();
        // 已缓冲缓存条（PiliPlus `_drawBufferedBar` 等价）：叠在 Slider
        // **上方**的半透明细条。
        //
        // 显示**绝对**缓冲范围 [0 → buffered_secs]，不绑定当前播放位置。
        // 之前用 [position → buffered_secs]（相对范围），seek 回退时整条跟随
        // position 左移——用户反馈「拖回进度条时缓冲条跟着退，缓冲不应该
        // 跟着降低」。缓冲是独立于播放位置的下载状态，seek 不应影响其显示。
        // 缓冲条长度按 `slider_w`（`on_size_changed` 实测的真实宽度）换算。
        let buf_ratio = if duration > 1.0 {
            (buffered_secs / duration).clamp(0.0, 1.0)
        } else {
            0.0
        };
        // 有缓存时至少 2px 可见（慢网下缓存占总长比例极小（如 0.3%），
        // 纯按比例算宽度 <1px 完全看不到——用户反馈"缓存进度条看不到"）。
        let buf_w = (slider_w * buf_ratio.max(0.0)).max(if buffered_secs > 0.0 { 2.0 } else { 0.0 });
        // PiliPlus `bufferedBarColor = primary.withValues(alpha: 0.4)`：
        // 主题粉 40% 透明度（#FB7299 @ 40%），与已播区粉色 fill 同色系。
        let buffered_bar: View = Border::new()
            .height(4.0)
            .width(buf_w)
            .background(Color {
                a: 102,
                r: 0xFB,
                g: 0x72,
                b: 0x99,
            })
            .corner_radius(Self::BUFFER_BAR_RADIUS_PX)
            .margin(Thickness::uniform(0.0))
            .horizontal_alignment(HorizontalAlignment::Left)
            .vertical_alignment(VerticalAlignment::Center)
            // 缓存条不参与 hit test（`Border::is_hit_test_visible(false)`）：
            // 它盖在 Slider 轨道上方，若参与命中判定会把拖拽起点吃掉。
            .is_hit_test_visible(false)
            .content(StackPanel::new()).into();
        // 进度条 cell：Slider + 缓存条叠加（Grid 同 cell）。
        // WinUI Slider 自带 tooltip 显示裸秒数（"1234"），已被
        // `.is_thumb_tool_tip_enabled(false)` 关掉——自绘 tooltip 显示时间点
        // （fmt_duration_ms）。tooltip 元素始终存在（opacity 切换，避免 mirror
        // bug），显示条件 = 距最近一次**用户拖拽** <600ms（LAST_VALUE_AT 只在
        // 用户拖拽时刷新，轮询程序刷新已过滤）或指针停在进度条上（`slider_hover`）。
        //
        // ⚠️ **气泡（`drag_tip`）刻意不在这里**（旧实现在这一行，所以被截）：
        // 本 cell 高 34 DIP，而带预览图的气泡高达 `sprite_img_h + 34`（大窗口
        // 下 ≈ 310 DIP）。它原先靠 `margin(top = -tip_up)` 往上顶，而顶出去
        // 的部分要经过 `slider_cell` → 控制条内层 `StackPanel` → 控制条
        // `Border`（`VerticalAlignment::Bottom`、自身只有约 100 DIP 高）这一串
        // 容器才到视频区，**任何一环裁剪都会只留一条边**。用户反馈"被控制条
        // 截住了，没有弹出来显示"即此。现在气泡作为**独立层**由
        // [`PlayerWindow::player_area`] 摆到控制条**上方**（与
        // `style_panel_layer` / `danmaku_input_layer` 同一套路）。
        let slider_cell: View = Grid::new()
            .columns([GridLength::Star(1.0)])
            .height(34.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            // 两个子元素都不定位：Grid 无 rows/columns 时默认全部落在 (0,0)，
            // 即天然叠放（Slider + 缓存条）。`View` 上没有
            // `GridChildExt` / `LayoutControl`，所以不能对它们调 `grid_row`。
            .children((slider_elem, buffered_bar)).into();
        // 指针 hover 探测层：`Slider` 没有指针事件，`Border` 有
        // `on_pointer_entered/exited`——包一层挂事件（子元素 Slider 的指针事件会
        // 冒泡到 Border），进入/离开排队 `PlayerMsg::SetSliderHover`，移动排队
        // `SetSliderHoverPos(info.x)`（任务 ② 的 hover 跟随：气泡时间点随指针走）。
        let slider_hover_layer: View = Border::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .on_pointer_entered(
                cx.callback(|_info: PointerEventInfo| PlayerMsg::SetSliderHover(true)),
            )
            // **节流**（同 `controls_pointer_moved` 的形态与理由）：指针移动
            // 事件在数百 Hz 到达，而每条消息都会让组件标脏 → 整棵 `view()` 重建
            // + 全量 reconcile。原实现无节流，鼠标停在进度条上（**不点**）就足以
            // 把整窗重渲染拉到几百次/秒 —— 一次重建就是几百次 String 分配 +
            // 数百控件属性下发。
            //
            // 节流窗口 60ms：气泡时间点的跟随精度肉眼无差（16ms/帧都嫌快），
            // 而重渲染频率从数百/s 降到 ≤17/s。
            .on_pointer_moved({
                let ping_at = self.slider_hover_ping_at.clone();
                let sender = cx.sender();
                // **节流必须"不发送"**：`PlayerMsg::Noop` 仍是一条消息，而"收消息
                // 即标脏 → 整棵 `view()` 重建 + 全量 reconcile"（见上方说明）——
                // 返回 Noop 等于没节流。这里改用原生 `Callback<PointerEventInfo>`
                // （返回 `()`），节流窗口内直接 return 不投递，与同文件
                // `controls_pointer_moved` 同款。
                Callback::new(move |info: PointerEventInfo| {
                    let now = policy_now_ms();
                    if now.saturating_sub(ping_at.get()) < SLIDER_HOVER_PING_THROTTLE_MS {
                        return;
                    }
                    ping_at.set(now);
                    let _ = sender.send(PlayerMsg::SetSliderHoverPos(info.x));
                })
            })
            .on_pointer_exited(
                cx.callback(|_info: PointerEventInfo| PlayerMsg::SetSliderHover(false)),
            )
            .content(slider_cell).into();

        // 播放/暂停按钮：真实 `Button`——`background` / `foreground` / `padding`
        // 都在（粉色底 + 白字），圆角用轻量样式资源 `ControlCornerRadius`。
        // 回调排队 `TogglePlay`（update 里 `p.pause()` / `p.play()` 真正改内核
        // 状态，500ms 轮询读回一致）；未 open 过则由 `TogglePlay` 内部走完整 open。
        let play_pause_btn: View = Button::new()
            .background(kit::accent())
            .foreground(Color {
                a: 255,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            })
            .padding(Thickness::xy(12.0, 6.0))
                    .corner_radius(CornerRadius::uniform(Self::CONTROL_RADIUS_PX))
                    // `resource_overrides` 的 `ControlCornerRadius` 承担）。
            .resource_overrides(Self::control_corner())
            // ⚠️ **不设 `grid_row` / `grid_column`**：它现在被包在 `play_row` 这个
            // 横向 StackPanel 里（合集的上一集/下一集夹在两侧），行列定位由
            // `play_row` 承担。留着会在 StackPanel 里变成一句没人读的定位。
            .on_click(cx.callback({
                let playing = is_playing;
                move |_: ()| {
                    if playing {
                        PlayerMsg::TogglePlay
                    } else {
                        PlayerMsg::RequestPlay
                    }
                }
            }))
            .content(text_block(if is_playing {
                "⏸ 暂停"
            } else {
                "▶ 播放"
            })).into();

        // 合集「上一集 / 下一集」（用户 2026-09-29 反馈："对于那些在集合里边的那些
        // 视频，它可以有向左向右这个按钮"）。
        //
        // **只在属于合集时出现**：单个视频没有"上一集"的概念，挂两颗永远点不动的
        // 按钮只是噪音。合集内到头/到尾则**显示但置灰** —— 和 B 站一致，也让用户
        // 看得出"这个合集还有更多，只是你已经到头了"，比整组消失更容易理解。
        let (prev_bvid, next_bvid) = detail.collection.as_ref().map_or((None, None), |c| {
            collection_neighbours(&c.videos, &detail.bvid)
        });
        let in_collection = detail.collection.is_some();
        // 造一颗方向按钮。`tooltip` 会把 builder 转成 `AttachedView`（`MenuExt` 的
        // 同款机制），所以它必须**最后**调 —— 中间还要接 `is_enabled` / `on_click`。
        let mk = |symbol: Symbol, target: &Option<String>, tip: &str| -> View {
            let base = || {
                Button::new()
                    .corner_radius(CornerRadius::uniform(Self::CONTROL_RADIUS_PX))
                    // `resource_overrides` 的 `ControlCornerRadius` 承担，见下一行）。
                    .resource_overrides(Self::control_corner())
                    .width(40.0)
                    .height(32.0)
                    .padding(Thickness::uniform(0.0))
            };
            match target {
                // 置灰时**不挂回调**：`is_enabled(false)` 已经拦得住，但少挂一条
                // 回调就少一条"点了没反应"的路径。
                Some(bvid) => base()
                    .is_enabled(true)
                    .on_click(cx.message(PlayerMsg::SetBvid(bvid.clone())))
                    .content(SymbolIcon::new().symbol(symbol))
                    .tooltip(tip)
                    .into(),
                None => base()
                    .is_enabled(false)
                    .content(SymbolIcon::new().symbol(symbol))
                    .tooltip(tip)
                    .into(),
            }
        };
        // 播放键这一格 = [上一集] + 播放/暂停 + [下一集]（方括号 = 仅合集时出现）。
        //
        // **三项恒定、不用 keyed**：`IntoViews` 只实现了元组与定长数组，没有 `Vec`，
        // 而子元素个数确实会随合集有无而变。解法是缺位放 `StackPanel::new().into()`（零尺寸
        // Fragment，StackPanel 不为它留宽）—— 于是位置 0/1/2 恒定，播放键始终在
        // 位置 1，从有合集切到无合集时它**不会被重建**（重建会丢掉按下播放时的
        // 状态）。用 `keyed_fragment` 反而要额外维护一份 key 名单。
        let prev_btn = if in_collection {
            mk(Symbol::Previous, &prev_bvid, "上一集")
        } else {
            StackPanel::new().into()
        };
        let next_btn = if in_collection {
            mk(Symbol::Next, &next_bvid, "下一集")
        } else {
            StackPanel::new().into()
        };
        let play_row: View = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(6.0)
            .vertical_alignment(VerticalAlignment::Center)
            .grid_row(1)
            .grid_column(0)
            .children((prev_btn, play_pause_btn, next_btn))
            .into();

        // col1（第二行）右侧控制组：时间/倍速/弹幕/音量/画质/字幕/样式/全屏。
        //
        // **这一组是 `Auto` 列、不可压缩**，实测 10 个控件的固有宽度合计约
        // 900px（"画质 自动(1080P)" 最长）。用户 2026-09-14 反馈"窗口比较小的
        // 时候右侧这几个按钮会被切到窗口外边去，看不到"——就是它把 `Auto` 列
        // 撑到超过窗口宽度。本轮的处理是**逐项缩短文案**（去掉动作前缀与 emoji：
        // emoji 在当前字体栈下不渲染，截图里只剩纯文字），并把弹幕开关这类
        // "图标＋短词"化；仍不足以在 1120 宽窗口下放满时，低优先级项由后续的
        // 宽度分级接手（reactor 无 `WrapPanel`/`AdaptiveTrigger`，分级需要
        // `cx.on_window_size`，见 `docs/research/reactor-capability-audit.md` §4）。
        let right_group = StackPanel::new()
            .orientation(Orientation::Horizontal)
            // 6px（原 10）：图标化之后每个按钮的内容都比中文标签窄得多，
            // 再用 10px 间距会显得松散、不成组（用户 2026-09-14 反馈
            // "排列不够整齐、不够靠近、显得太乱"）。
            .spacing(6.0)
            .vertical_alignment(VerticalAlignment::Center)
            // **靠右对齐**：它坐在 `Star` 列里，不声明就会贴着左边缘，与
            // "右侧控制组"的语义（以及旧版单行布局下它在窗口右侧的观感）不符。
            .horizontal_alignment(HorizontalAlignment::Right)
            .grid_row(1)
            .grid_column(1)
            .children((
                // 时间文本不在这里了：它属于进度条那一行（见 `slider_slot`），
                // 留在控件组里会白吃约 100px 宽度。
                // 倍速（B站风格：下拉选档位，显示当前倍速）
                {
                    // 3.0 是用户点名的档位（2026-09-14：看录播/网课常用）
                    const RATES: [f64; 7] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0];
                    let current_idx = RATES
                        .iter()
                        .position(|r| (*r - rate).abs() < 0.01)
                        .unwrap_or(2);
                    let items: Vec<String> = RATES.iter().map(|r| format!("{r:.2}x")).collect();
                    // `ComboBox` 的条目走 `.items_source(items)`（新版写法）；
                    // 表头标签用 `SlotView::new(ComboBoxSlot::Header, ..)` 放进
                    // `.slots()`；`selected_index` 是 `Option<usize>`（None = 清空
                    // 选择）；`on_selection_changed` 给 `Option<usize>`。
                    ComboBox::new()
                        // 圆角：与控制条其余控件同一档（6px）。**必须显式设**——
                        // 全局 `ControlCornerRadius` 注入已因启动即崩停用（见
                        // `src/app.rs::run` 的长注释），不设就吃模板默认的 4px，
                        // 与同排 6px 的按钮割裂。机制与依据见 `control_corner`。
                        .corner_radius(Self::CONTROL_RADIUS_PX)
                        .resource_overrides(Self::control_corner())
                        .items_source(items)
                        .selected_index(Some(current_idx))
                        // 旧回调：写 rate_ref（真实源）+ `p.set_rate` + 更新 play_state。
                        // 新版统一排队 `PlayerMsg::SetRate`（update 里同时写 rate_ref
                        // 与 play_state，等效旧三件事）。
                        .on_selection_changed(cx.callback(|idx: Option<usize>| {
                            let r = idx.and_then(|i| RATES.get(i)).copied().unwrap_or(1.0);
                            PlayerMsg::SetRate(r)
                        }))
                        // **不挂 `header`**：那"倍速"两个字会把整个 ComboBox 撑得
                        // 比同排的画质/字幕宽，且与它们对不齐（用户 2026-09-14：
                        // "加了'倍速'两个字就导致不能一行、不平齐了，去掉就行"）。
                        // 倍速的语义由控件自身显示的 "1.00x" 自明，不需要标题。
                },
                // 弹幕开关（接 Erika `set_danmaku_enabled`；真实源写
                // `danmaku_enabled`，供轮询/喂入读取——否则 500ms 轮询重建会把
                // 开关覆盖回开）。新版 `ToggleButton`：`.is_checked(..)` +
                // `.on_is_checked_changed(..)` + `.content(..)`，回调排队
                // `PlayerMsg::SetDanmakuOn`（update 里同时写 danmaku_enabled +
                // play_state + **内核**）。
                //
                // 图标化：中文长文案是控制条在窄窗下被撑爆的主因之一
                //（PiliPlus 的底部条上一个中文长文案都没有，见
                // `docs/research/piliplus-player-ui.md` §1），文字改由 tooltip 承担。
                ToggleButton::new()
                    .is_checked(danmaku_on)
                        // ⚠️ 迁移：新版 `on_is_checked_changed` 的载荷是 `Option<bool>`。
                        .on_is_checked_changed(cx.callback(|on: Option<bool>| {
                            PlayerMsg::SetDanmakuOn(on == Some(true))
                        }))
                    // ⚠️ 新版 `ToggleButton` 没有 `corner_radius`（圆角由下一行的
                    // `resource_overrides` 的 `ControlCornerRadius` 承担）。
                    .resource_overrides(Self::control_corner())
                    // `ToggleButton` **没有暴露 `padding`**（只有 `Button` 有），
                    // 所以改不掉模板默认的左右 11px 内边距——只能把外框放宽
                    // （40 + 约两倍内边距）去补偿，让图标的**可视尺寸**与旁边那几颗
                    // 40×32 的 Button 对齐；高度 32 与它们同基线。
                    .width(52.0)
                    .height(32.0)
                    .content(SymbolIcon::new().symbol(Symbol::Message))
                    .tooltip("弹幕开关"),
                // 发弹幕（点击弹出输入框浮层，控制条上方）。与两个样式面板互斥。
                {
                    let label = if danmaku_input_open {
                        "关闭弹幕输入框"
                    } else {
                        "发弹幕"
                    };
                    Button::new()
                        .on_click(cx.callback(move |_: ()| {
                            // 旧：set_style(false) + set_danmaku_style(false) +
                            // set_open(!danmaku_input_open)。新版一次回调只能排一条
                            // 消息 → 只发 `SetDanmakuInputOpen`，两个样式面板由
                            // update 里该分支的互斥逻辑（同时关闭面板）承担。
                            // `style_open` / `danmaku_style_open` 是渲染期快照，这里
                            // 仅作为"两个面板互斥"的说明性引用保留（不再改变行为）。
                            let _ = (style_open, danmaku_style_open);
                            PlayerMsg::SetDanmakuInputOpen(!danmaku_input_open)
                        }))
                    .corner_radius(CornerRadius::uniform(Self::CONTROL_RADIUS_PX))
                    // `resource_overrides` 的 `ControlCornerRadius` 承担）。
                        .resource_overrides(Self::control_corner())
                        .width(40.0)
                        .height(32.0)
                        .padding(Thickness::uniform(0.0))
                        .content(SymbolIcon::new().symbol(Symbol::Edit))
                        .tooltip(label)
                },
                // 音量（旧 `Slider::new(volume).range(0.0, 1.0).step(0.05)`）；
                // 回调排队 `PlayerMsg::SetVolume(v)`（v 已是 0..1，与旧
                // `p.set_volume(v)` 单位一致）。
                Slider::new()
                    .value(volume)
                    .minimum(0.0)
                    .maximum(1.0)
                    .step_frequency(0.05)
                    // 72px（原 100）：控制条在窄窗下最缺的就是横向空间，
                    // 而音量是这条上唯一"不需要精确读数"的连续量。
                    .width(72.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .on_value_changed(cx.callback(|v: f64| PlayerMsg::SetVolume(v))),
                // 画质（菜单式下拉，"自动"档 + 会员档置灰）
                self.quality_combo(detail, auto_qn, cx),
                // 编码（AVC / HEVC / AV1）：换的是同清晰度下的**哪一条流**，
                // 内部走与画质切换同一条重拉流程。按实际在播的编码显示。
                self.codec_combo(detail, cx),
                // 字幕「CC」按钮（PiliPlus `BottomControlType.subtitle` 形态：
                // 纯图标按钮 + 弹出"关闭字幕 / 轨道列表"菜单；人工与 AI 字幕
                // 同在列表里，AI 已标（AI））。
                //
                // **无任一轨（含 AI）→ 直接不显示**（用户补充需求：字幕为空白时
                // 不显示字幕按钮这个控件）。`StackPanel::new().into()` 是零尺寸 Fragment，
                // StackPanel 不为其布局 → 其余按钮自然平移、不留空洞。
                if subtitle_button_visible(subtitle_list.len()) {
                    self.subtitle_button(subtitle_list, subtitle_current)
                } else {
                    StackPanel::new().into()
                },
                // 字幕样式（打开调节面板；无字幕轨道也可先调好，作用于之后选中的字幕）。
                // 与弹幕面板互斥：开字幕面板先关弹幕面板。
                Button::new()
                        .on_click(cx.callback(move |_: ()| PlayerMsg::SetStyleOpen(!style_open)))
                    .corner_radius(CornerRadius::uniform(Self::CONTROL_RADIUS_PX))
                    // `resource_overrides` 的 `ControlCornerRadius` 承担）。
                    .resource_overrides(Self::control_corner())
                    .width(40.0)
                    .height(32.0)
                    .padding(Thickness::uniform(0.0))
                    .content(SymbolIcon::new().symbol(Symbol::Font))
                    .tooltip("字幕样式"),
                // 弹幕样式（打开调节面板：字号/透明度/描边/阴影）。与字幕面板互斥。
                Button::new()
                    .on_click(cx.callback(move |_: ()| {
                        PlayerMsg::SetDanmakuStyleOpen(!danmaku_style_open)
                    }))
                    .corner_radius(CornerRadius::uniform(Self::CONTROL_RADIUS_PX))
                    // `resource_overrides` 的 `ControlCornerRadius` 承担）。
                    .resource_overrides(Self::control_corner())
                    .width(40.0)
                    .height(32.0)
                    .padding(Thickness::uniform(0.0))
                    .content(SymbolIcon::new().symbol(Symbol::FontSize))
                    .tooltip("弹幕样式"),
                // 全屏（按钮切换）
                // `AcceleratorKey` 只暴露 Add/Decimal/Divide/Down/Enter/Left/
                // Multiply/N/NumberPad0-9/P/R/Right/Space/Subtract/Up，**没有
                // F / M / Escape**，因此全屏（F）、退出全屏（Esc）、静音（M）
                // 三个快捷键无法注册，全屏只能点按钮完成；静音无替代按钮（用
                // 音量滑块，见 `accelerators` 段落）。点击走 `PlayerMsg::SetFullscreen`。
                //
                // ⚠️ 按钮文案**不要再写键位**：旧文案是
                // `"⛶ 全屏 (F)"` / `"⤢ 退出全屏 (F / Esc)"`，而实际上按 F / Esc
                // 完全没反应（库没暴露这两个键，native 映射表里也没有）——
                // 文案在向用户承诺一个不存在的功能。要真快捷键得改 windows-rs
                // 的 AcceleratorKey，不在本仓库范围。此处只如实写动作名。
                // 「铺满窗口」：只收起右侧信息栏/简介，**窗口仍是普通窗口**（不无边框）。
                //
                // 与右边那个全屏按钮是两个独立姿态，不是同一个开关的两档：
                // 用户想"一边看视频一边瞄评论"时要的是这个，而全屏下鼠标不在
                // 窗口上时连控制条都难以唤出。此前这两件事被同一个 bool 管着，
                // 中间档根本无法表达。
                //
                // 图标用 `BackToWindow` 而不是文本：它是"还原成带窗口的形态"的
                // 通用符号，而收起侧栏并不改变窗口形态，语义上略有出入——但
                // WinUI 没有"收起侧栏"这一类图标，这已经是最贴近的选择。
                Button::new()
                    .on_click(cx.message(PlayerMsg::SetPanelCollapsed(!is_panel_collapsed)))
                    .corner_radius(CornerRadius::uniform(Self::CONTROL_RADIUS_PX))
                    // `resource_overrides` 的 `ControlCornerRadius` 承担）。
                    .resource_overrides(Self::control_corner())
                    .width(40.0)
                    .height(32.0)
                    .padding(Thickness::uniform(0.0))
                    .content(SymbolIcon::new().symbol(Symbol::BackToWindow))
                    .tooltip(if is_fullscreen {
                        "切到铺满窗口（退出全屏）"
                    } else if is_panel_collapsed {
                        "展开侧栏"
                    } else {
                        "铺满窗口（收起侧栏，仍是窗口）"
                    }),
                Button::new()
                    .on_click(cx.message(PlayerMsg::SetFullscreen(!is_fullscreen)))
                    .corner_radius(CornerRadius::uniform(Self::CONTROL_RADIUS_PX))
                    // `resource_overrides` 的 `ControlCornerRadius` 承担）。
                    .resource_overrides(Self::control_corner())
                    .width(40.0)
                    .height(32.0)
                    .padding(Thickness::uniform(0.0))
                    .content(SymbolIcon::new().symbol(Symbol::FullScreen))
                    .tooltip(if is_fullscreen {
                        "退出全屏"
                    } else {
                        "全屏"
                    }),
            ));

        // 进度条 cell 的列定位：`slider_hover_layer` 已是 `View`（不能再调
        // `grid_column`）→ 外面套一层单格 Grid 承载定位。
        // 第一行 = 进度条（Star，吃掉除时间外的全部宽度）+ 时间文本（Auto）。
        // 时间放在这里而不是控件组：它本来就描述进度，且控件组那边每秒都缺
        // 约 100px 宽度（见上面 right_group 的注释）。
        let slider_slot: View = Grid::new()
            .columns([GridLength::Star(1.0), GridLength::Auto])
            .column_spacing(10.0)
            .grid_row(0)
            .grid_column(0)
            .grid_column_span(2)
            .children((
                Grid::new()
                    .columns([GridLength::Star(1.0)])
                    // **必须显式声明列**：reactor 只在子元素显式声明了
                    // `grid_column` 时才下发 `Grid.SetColumn`（见
                    // `windows-rs/crates/libs/reactor/src/element.rs` 的
                    // `GridChildExt` 实现），不声明就全部落在第 0 列——那样
                    // 时间文本会压在进度条上面、`Auto` 列恒为 0 宽。
                    .grid_column(0)
                    .children((slider_hover_layer,)),
                text_block(pos_text)
                    .font_size(12.0)
                    .foreground(kit::text_secondary())
                    .vertical_alignment(VerticalAlignment::Center)
                    .grid_column(1),
            )).into();

        // 控制条布局：**两行**。
        //
        // 旧版是单行三列 `[Auto, Star(1.0), Auto]`（播放 | 进度条 | 其余控件），
        // 进度条吃"剩余宽度"。问题出在 reactor 的 `GridLength` 只有
        // Auto / Pixel / Star 三种、**没有 MinWidth**（`reactor-capability-audit.md`
        // §4），而右列是 `Auto`、**永不被压缩**：右侧控件的固有宽度一旦超过
        // 窗口，Star 列就被压到 0 —— 用户截图里"整个进度条就看不见了"即此
        //（slider 内已有 `if w > 1.0` 兜底，说明作者早预期宽度可能 <1px，
        //  但兜底只是不画，并没有让进度条活下来）；同时超出的部分溢出到
        // 窗口外被裁 —— "右侧这几个按钮会被切到窗口外边去，看不到"。
        //
        // 现在把进度条抬到**独立一行并跨满两列**：它永远拿得到整窗宽度，
        // 与右侧控件组占多宽再无关系（PiliPlus 的控制条在窄窗下进度条仍铺满，
        // 见 `docs/research/piliplus-player-ui.md` §2）。第二行只剩"播放键 +
        // 控件组"，可用宽度比旧版单行多出一个进度条的空间。
        // 控制条本体（第 0 项）+ 气泡（第 1 项，见本函数文档）。
        (
            Grid::new()
                .rows([GridLength::Auto, GridLength::Auto])
                .row_spacing(6.0)
                .columns([GridLength::Auto, GridLength::Star(1.0)])
                .column_spacing(10.0)
                .children((play_row, slider_slot, right_group)).into(),
            drag_tip,
        )
    }

    /// 画质下拉（菜单式）：列表头"自动"项 + 可用档位。
    /// "自动"模式（auto_qn=true）下按钮显示"画质 自动"，ABR 按实测带宽动态
    /// 升降档；点具体档位退出自动并切流。
    ///
    /// 会员专属档位（qn > max_available_qn）用 disabled 菜单项：字灰 + 不可点。
    /// 新版菜单 API：`Menu::new([MenuItem::item(key, label),
    /// MenuItem::disabled(key, label)], cb)` + `Button::menu(menu)`（`MenuExt`）。
    /// **回调拿到的是 label（显示文本）而不是 key**（reactor 在
    /// `native/winui/mod.rs` 的 `MenuFlyoutItem::Click` 里派发 `label`，`key`
    /// 不参与派发）——所以解析必须走 label，但**不能拿显示文本当业务值**（见
    /// 下面 label 里编入下标的那段说明）。
    ///
    /// ⚠️ 菜单回调**必须用 `self.quality_pick_cb`（实例字段里缓存的那一个）**，
    /// 不能在这里现造：`Menu` 的相等性依赖回调相等，而捕获型闭包的 `Callback`
    /// identity 恒为 `None`（`core/component/mod.rs` 的
    /// `ComponentContext::callback`，1033-1041 行只给
    /// `size_of::<F>() == 0` 的无捕获闭包发稳定 identity），只能靠
    /// `Rc::ptr_eq` —— 每帧新建必然不等 → `planner/view.rs` 的 `Menu` 分支没有
    /// 相等短路 → 引擎无条件 `revision += 1` → 原生侧 `SetFlyout(None)` 后
    /// **重建 MenuFlyout**（`native/winui/mod.rs`）→ 播放页每 500ms 轮询重渲染，
    /// **菜单刚弹出就被自己关掉**，而且 `core/pump/native_work.rs` 对 revision
    /// 不匹配的点击**直接丢弃（无诊断）** → 用户"点了没反应"。
    /// 缓存同一个 `Rc`（每帧 clone）→ `ptr_eq` 成立 → 帧间相等 → 不再重建。
    fn quality_combo(
        &self,
        detail: &VideoDetailModel,
        auto_qn: bool,
        cx: &mut ViewContext<Self>,
    ) -> View {
        let _ = cx;
        if detail.qualities.is_empty() {
            // 无档位（详情还没回来 / 拉取失败）：同样是**禁用态 + 圆角**，
            // 不能退回 WinUI 模板默认的 4px（那是同一排 6px 之外的第二种圆角）。
            return Button::new()
                .is_enabled(false)
                    .corner_radius(CornerRadius::uniform(Self::CONTROL_RADIUS_PX))
                    // `resource_overrides` 的 `ControlCornerRadius` 承担）。
                .resource_overrides(Self::control_corner())
                .padding(Thickness::xy(12.0, 6.0))
                .content("画质 自动")
                .tooltip("档位表未就绪")
                .into();
        }
        let cur_desc = detail
            .qualities
            .iter()
            .find(|(qn, _)| *qn == detail.current_qn)
            .map(|(_, d)| d.clone())
            .unwrap_or_else(|| "自动".to_string());
        // 快照 (qn, 描述, 是否可用)：头部"自动"项（AUTO_QN 哨兵，恒可用）。
        //
        // ⚠️ **第三位恒为 `true`**（2026-09-29 由 `qn <= max_available_qn` 改）：
        // 用户要求"从 360P 到 8K 所有选项都提供，不会被限制住"。会员专属档原本
        // 置灰不可点，而**设置页的偏好列表是全量的** —— 同一个"能不能选 4K"的
        // 问题，两个入口给两个答案，用户只能靠猜。统一成"都能点"之后：服务端按
        // 权限下发最近的可用档，`detail.current_qn` 拿回**实际生效**的 qn，按钮
        // 文案随即显示真实档位。**不选**才是没有上限的选择——置灰只告诉用户
        // "你不够格"，没告诉他实际会拿到什么。
        let snapshot: Vec<(u64, String, bool)> =
            once((AUTO_QN, "自动".to_string(), true))
                .chain(
                    detail
                        .qualities
                        .iter()
                        .map(|(qn, desc)| (*qn, desc.clone(), true)),
                )
                .collect();
        // **快照 move 进共享槽、菜单项只借用**：原先先 `snapshot.clone()` 写槽、
            // 再 `snapshot.iter()` 建菜单项，等于整表 String 拷两遍。改成先建
            // `items`（只借 `&snapshot`），最后把 `snapshot` **move** 进槽——
            // 少一整轮 N×String 分配。槽的语义不变（每次渲染刷新成当前档位表）。
            let items: Vec<MenuItem> = snapshot
            .iter()
            .enumerate()
            .map(|(idx, (_qn, desc, _enabled))| {
                // label **就是档位描述本身**（不是短名）——菜单里要靠描述区分
                // 同分辨率的不同档（"1080P 高清" / "1080P 60帧" / "1080P+ 高码率"），
                // 三条都缩成 "1080P" 就成了同名词、用户无从下手。短名只用在**按钮**上。
                //
                // 全部 `MenuItem::item`（可点）：会员专属档原本走
                // `MenuItem::disabled(.. "（会员）"）` 置灰，与设置页那份**全量**偏好
                // 列表口径相反 —— 同一个"能不能选 4K"两个入口两个答案。用户
                // 2026-09-29 明确要求"所有选项全部提供，不会被限制住"。
                //
                // 旧实现是把下标编进 label 尾部（描述 + 零宽空格 + 下标），指望
                // 零宽空格不可见——但它在 WinUI 菜单里会被渲染成一段可见空隙，
                // 于是用户看到的是"自动0 / 超清 4K1 / 高清 1080P+2"这种带
                // 数字尾巴的怪东西（用户 2026-09-14 两次反馈）。现在按**描述**
                // 反查、不需要编下标：`desc` 来自 B 站返回的档位表
                // （`detail.qualities`），同一支视频内不会重复。
                MenuItem::item(format!("q{idx}"), desc.clone())
            })
            .collect();
        // **把快照写进共享槽**：回调不捕获快照（那样每帧一份新闭包 —— 见函数
        // 文档），而是读这个槽，所以每次渲染都要刷新它，保证点击时反查的是
        // "当前这支视频的档位表"。放在这里 = move（不是 clone）。
        *self.quality_menu_state.borrow_mut() = snapshot;
        let cb = self.quality_pick_cb.clone();
        Button::new()
            // 圆角：与控制条其余控件同一档（6px）。**这一处此前漏了**——画质是
            // 这条栏上唯一没有显式设圆角的按钮，于是停在 `DefaultButtonStyle`
            // 模板默认的 `ControlCornerRadius`（4px），在整排 6px 里就是用户
            // 说的"直角"。元素级 `Control.CornerRadius` DP 是生效路径（native
            // `SetCornerRadius`），理由与依据见 `control_corner` 的文档。
                    .corner_radius(CornerRadius::uniform(Self::CONTROL_RADIUS_PX))
                    // `resource_overrides` 的 `ControlCornerRadius` 承担）。
            .resource_overrides(Self::control_corner())
            // 内边距显式对齐播放键（`Thickness::xy(12.0, 6.0)`），不再吃模板
            // 默认的 `ButtonPadding`（11,5,11,6）——同一排的文字按钮同高同留白。
            .padding(Thickness::xy(12.0, 6.0))
            .content(
                // **只显示分辨率**（用户 2026-09-29："1080P 就显示 1080P 就行了，
                // 不需要'高清'啊什么玩意"）。B 站的 `accept_description` 本身带
                // 画质形容词（"高清 1080P" / "4K 超清" / "1080P 更高画质"），
                // 直接拿来当按钮文案就会把那些汉字端出来。`quality_short_name`
                // 负责只留分辨率 token；**没有分辨率的档位**（"杜比视界"、"HDR 真彩"）
                // 原样返回 —— 那种描述里根本没有"1080P"可摘，硬剥会把名字剥没。
                //
                // 自动模式仍把当前实际档位带上（"自动(1080P)"），免得用户只看到
                // "自动"还得去猜分辨率。
                if auto_qn {
                    format!("自动({})", quality_short_name(&cur_desc))
                } else {
                    quality_short_name(&cur_desc).to_string()
                },
            )
            // `.menu()` 来自 `MenuExt`（`Into<View>` 的扩展 trait）；新版本返回
            // `AttachedView<Self>`，必须**最后**调用（`.content()` 消费 builder 并
            // 返回 `View`），再用 `.into()` 解回 `View`（`From<AttachedView<T>>`）。
            .menu(Menu::new(items, cb))
            .into()
    }

    /// **编码按钮**（AVC / HEVC / AV1）—— 用户手动换解码格式的地方。
    ///
    /// 按钮文案显示**实际正在播**的编码（`detail.current_codec`），不是用户偏好。
    /// 两者可能不同：老视频只给 AVC 流，用户选了 HEVC 也会退回 AVC。此时按钮显示
    /// 真实值（AVC），用户至少能从"我选了 HEVC 但按钮还是 AVC"看出没生效，而不会
    /// 被一个撒谎的标签误导。菜单里则把**偏好**那一项标出来。
    ///
    /// 样式与 `quality_combo` 完全同款（同圆角 / 同内边距 / 同 resource override），
    /// 免得控制条上并排两个按钮一个圆一个直角。
    fn codec_combo(&self, detail: &VideoDetailModel, cx: &mut ViewContext<Self>) -> View {
        let _ = cx;
        let actual = detail.current_codec;
        let prefer = crate::prefs::playback::codec();
        // 编码只有 3 个（`Codec::ALL` 是编译期定长数组），但按钮**每帧都重建**
        // （控制条每秒至少 5 拍），原实现每拍约 9 次 `String` 分配，其中一条是
        // ~120 字节的中文 tooltip。这里把能省的都省掉：
        //   · 菜单项 label 用 `String::with_capacity` 一次成型，不再
        //     `to_string()` + `push_str` ×2（最多 3 次分配 → 1 次）；
        //   · `MenuItem::item` 的 key 是**编译期常量**，不再 `format!`；
        //   · tooltip 的固定说明文字改成 `&'static str` 拼接，只对变化的两段
        //     （编码名 / codecs 串）分配一次。
        let items: Vec<MenuItem> = crate::model::Codec::ALL
            .into_iter()
            .map(|c| {
                // 菜单 label 带 `· 当前` 标记的是**实际正在播**的那条；带 `· 偏好`
                // 的是下次打开会用的那条。两者不同就都标出来（切失败的场景）。
                let suffix = match (actual == Some(c), prefer == c && actual != Some(c)) {
                    (true, _) => " · 当前",
                    (false, true) => " · 偏好",
                    (false, false) => "",
                };
                let label = if suffix.is_empty() {
                    c.short_label().to_string()
                } else {
                    let mut s = String::with_capacity(c.short_label().len() + suffix.len());
                    s.push_str(c.short_label());
                    s.push_str(suffix);
                    s
                };
                // key 用编译期的稳定标识（`Codec::label()` 是 `&'static str`），
                // 不再每帧 `format!("codec:{}")`。
                MenuItem::item(c.menu_key(), label)
            })
            .collect();
        let cb = self.codec_pick_cb.clone();
        let content = match actual {
            Some(c) => c.short_label().to_string(),
            None => "编码 —".to_string(),
        };
        let tooltip = match actual {
            Some(c) => {
                let mut s = String::with_capacity(140);
                s.push_str("当前编码：");
                s.push_str(c.label());
                s.push('（');
                s.push_str(&detail.current_codec_name);
                s.push_str(
                    "）\n同一清晰度下 B 站会同时给 AVC/HEVC/AV1 三条流。\nHEVC 同画质码率约为 AVC 的一半，但老设备可能硬解不了。",
                );
                s
            }
            None => "编码信息未就绪".to_string(),
        };
        Button::new()
                    .corner_radius(CornerRadius::uniform(Self::CONTROL_RADIUS_PX))
                    // `resource_overrides` 的 `ControlCornerRadius` 承担）。
            .resource_overrides(Self::control_corner())
            .padding(Thickness::xy(12.0, 6.0))
            // 流还没拿到（详情未就绪 / 无 DASH 流）时显示"—"，禁用态比假装知道
            // 强：此时点菜单切了也没有任何流可换。
            //
            // ⚠️ `is_enabled` 必须在 `tooltip` **之前**：`tooltip` 把 builder 转成
            // `AttachedView`（`MenuExt` 同款机制），之后就没有 `is_enabled` 了。
            .is_enabled(actual.is_some())
            .content(content)
            .tooltip(tooltip)
            .menu(Menu::new(items, cb))
            .into()
    }

    /// 字幕「CC」按钮（PiliPlus `BottomControlType.subtitle` 形态）。
    ///
    /// **上游依据**（`D:\Projects\PiliPlus`；fork `D:\Projects\PiliNara` 同结构）：
    /// - 按钮本体：`plugin/pl_player/view/view.dart:730-744` —— 是
    ///   `SizedBox(width: widgetWidth, height: 30).child(Icon(.., size: 22, color:
    ///   Colors.white))`，**纯图标**按钮、**没有任何文字**；`val == 0`（关闭）与
    ///   选中态各用一颗 `closed_caption_off_*` 图标变体。
    /// - 点开的菜单：同文件 `:696-729` 的 `PopupMenuButton<int>` —— 第一项固定
    ///   `value: 0`、文案 `"关闭字幕"`（`:703-714`），其后
    ///   `subtitles.mapIndexed` 每轨一项、label 取 `e.lanDoc ?? e.lan`
    ///   （`:715-727`）。人工字幕与 AI 字幕**同在这一个 `subtitles` 列表里**
    ///   （AI 只是在 `lan_doc` 上带"（AI）"后缀，`models_new/video/video_play_info/
    ///   subtitle.dart:15-21`）。
    /// - 无轨道：`:747` 返回 `SizedBox.shrink()`（整颗按钮消失）。
    ///
    /// 与上游的**有意差异**（都更强，不是降级）：
    /// 1. 无轨道时**整颗按钮消失**（`subtitle_button_visible` 判据 + 本函数开头
    ///    的防御；与上游 `SizedBox.shrink()` 同语义）。中间版本是"禁用态灰 CC"
    ///    （2026-09-14 临时处理），用户 2026-09 复核时明确要求改回不显示——
    ///    挂载点用的是 `StackPanel::new().into()`（零尺寸，StackPanel 其余按钮自然平移，
    ///    不留空洞）。
    /// 2. 有轨道时按钮**小一号**（32×28，同排其它按钮 40×32）：用户原话——
    ///    人工字幕 / AI 字幕互为补充、都存在的，按钮"可以变小一点"。
    /// 3. **开启时整颗点亮**（accent 底 + 白图标）：上游靠两颗几乎同形的
    ///    `closed_caption_off_outlined` / `_rounded` 区分开/关，实机辨识度低；
    ///    "CC 亮起 = 字幕开着"也是常规客户端（B站 App / YouTube）的语言。
    /// 4. 菜单项带**单选勾选态**（`MenuItem::radio` → 原生
    ///    `RadioMenuFlyoutItem`，见 `native/winui/mod.rs:701-713`）：上游的
    ///    `PopupMenuButton` 用 `initialValue` 高亮当前项，语义相同。
    fn subtitle_button(&self, tracks: &[SubtitleTrackModel], current: usize) -> View {
        // 防御（挂载点已判）：无任一轨 → 不渲染任何控件（零尺寸占位）
        if !subtitle_button_visible(tracks.len()) {
            return StackPanel::new().into();
        }
        let items = subtitle_menu_labels(tracks, current);
        // 同一个 radio 组：菜单里同时只有一项带勾。
        const RADIO_GROUP: &str = "subtitle-track";
        // **先建菜单项（只借 `items`）、再把 labels move 进快照槽**：原实现先
        // `items.iter().map(|i| i.label.clone())` 收一份标签写槽，再在
        // `menu_items` 里逐项 `it.label.clone()` —— 同一份 N+1 个 `String`
        // 拷了两遍。`items` 此后不再被读，直接 `into_iter` 取走 label 即可。
        let menu_items: Vec<MenuItem> = items
            .iter()
            .enumerate()
            .map(|(i, it)| {
                MenuItem::radio(format!("sub{i}"), it.label.clone(), RADIO_GROUP, it.checked)
            })
            .collect();
        // 快照槽每帧刷新：回调不捕获快照（理由见 `subtitle_pick_cb` 字段注释），
        // 反查的是"当前这支视频的轨道表"。`subtitle_menu_labels` 保证 label 逐项
        // 唯一，所以下标反查是可靠的。
        *self.subtitle_menu_state.borrow_mut() =
            items.into_iter().map(|it| it.label).collect();
        let (enabled, active, tip) = subtitle_button_state(tracks.len(), current);
        Button::new()
            .is_enabled(enabled)
            // 底色/前景：**与同排其它控件一致**（2026-10-18 修正）。
            //
            // 两轮来回的历史，别再来回改：
            // 1. 最初是"透明底 + `kit::text_primary()`" → **浅色主题**下黑字形画在
            //    恒深的控制条上等于消失（用户："CC 字幕按钮它就黑掉了，看不见"）；
            // 2. 于是改成"恒定浅底 `#F3F3F6` + 深色字形" → **深色主题**下又过头：
            //    整排按钮都是透明底浅字形，只有 CC 是一颗白疙瘩（用户截图）。
            //
            // 根因是**控制条恒为深色半透明**（不跟 app 主题走），所以：
            // 字形必须**恒浅**、底必须**透明** —— 这样深浅两种 app 主题下都与邻居一致。
            // 开启态用主色标出来（"正在显示字幕"要一眼可见）。
            .background(Color { a: 0, r: 0, g: 0, b: 0 })
            .foreground(if active {
                kit::accent()
            } else {
                Color {
                    a: 255,
                    r: 0xff,
                    g: 0xff,
                    b: 0xff,
                }
            })
            .width(SUBTITLE_BTN_W)
            .height(SUBTITLE_BTN_H)
            .padding(Thickness::uniform(0.0))
            // 圆角：与控制条其余控件同一档（6px；两条路径的机制与 generic.xaml
            // 依据见 `control_corner`）。
                    .corner_radius(CornerRadius::uniform(Self::CONTROL_RADIUS_PX))
                    // `resource_overrides` 的 `ControlCornerRadius` 承担）。
            .resource_overrides(Self::control_corner())
            // 图标照搬上游语义：`Symbol::ClosedCaption` 是 WinUI 官方的"CC"字形
            // （native 映射 `crate::Symbol::ClosedCaption => bindings::Symbol::ClosedCaption`，
            // 见 `windows-rs/crates/libs/reactor/src/native/winui/generated.rs:3216`；
            // 该枚举值 = `57744` = `0xE190`，见同目录 `bindings.rs:33713`）。
            // **实测**：把 `0xE190` 分别用 `Segoe MDL2 Assets`（`segmdl2.ttf`）与
            // `Segoe Fluent Icons`（`SegoeIcons.ttf`）渲染成图，两套字体在该码点
            // 都是"方框内 CC"字形 —— 即用户要的那个 CC 按钮的图案。
            .content(SymbolIcon::new().symbol(Symbol::ClosedCaption))
            .tooltip(tip)
            // `.menu()` 来自 `MenuExt`（`Into<View>` 的扩展 trait）；新版本返回
            // `AttachedView<Self>` → 必须**最后**调用（`.content()` 消费 builder 并
            // 返回 `View`），再用 `.into()` 解回 `View`（`From<AttachedView<T>>`）。
            // 注意：之前的 `.tooltip()` 同样返回 `AttachedView`，链尾是
            // `AttachedView<AttachedView<View>>`——一次 `.into()` 即可全部解开。
            .menu(Menu::new(menu_items, self.subtitle_pick_cb.clone()))
            .into()
    }

    /// 字幕样式面板的一行：标签 + Slider + 数值（字号/描边/阴影/位置共用）。
    ///
    /// 新版滑块方向是显式属性：`Slider::orientation(Orientation::Horizontal)`。
    ///
    /// `on_value` 直接收 `Callback<f64>`（而不是 `impl Fn(f64)`）：调用点传进来的
    /// 是 `cx.callback(|v: f64| PlayerMsg::Xxx(v))` 这种**无捕获**映射，identity
    /// 跨帧稳定；旧签名强制在函数内置 `Callback::new(move |v| on_value(v))`，
    /// 每帧新建 → 每帧都不相等（理由见 `subtitle_pick_cb` 处注释）。
    fn style_slider_row(
        label: &str,
        min: f64,
        max: f64,
        step: f64,
        value: f64,
        format_value: impl Fn(f64) -> String + 'static,
        on_value: Callback<f64>,
    ) -> View {
        // **声明值必须 clamp 到 [min, max]**：`minimum` / `maximum` / `value`
        // 都是会下发的受控属性，越界的声明值会被原生控件 clamp，于是
        // "原生值 ≠ 声明值"永远成立 → 每帧重新下发 →
        // `SetValue → clamp → ValueChanged → observation → 重渲染` 的高频自激
        // 循环（表现为滑块拖不动 + 面板闪烁 + UI 线程忙）。
        // 持久化值来自 JSON（`prefs::subtitle::load`），其合法域比这里的 UI 域宽
        // （如 `font_scale` 0.25~4.0 vs 面板 0.5~2.0），旧版本写入或手改过的值
        // 完全可能越界。两头都夹：这里兜住 UI 域，prefs 的 load 再兜一层。
        let value = value.clamp(min, max);
        let slider: View = Slider::new()
            .value(value)
            .minimum(min)
            .maximum(max)
            .step_frequency(step)
            .orientation(Orientation::Horizontal)
            .width(130.0)
            .on_value_changed(on_value)
            .into();
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .vertical_alignment(VerticalAlignment::Center)
            .children((
                text_block(label)
                    .font_size(12.0)
                    .foreground(kit::text_secondary())
                    .width(44.0),
                slider,
                text_block(format_value(value))
                    .font_size(11.0)
                    .width(42.0),
            )).into()
    }

    /// 字幕样式调节面板（控制条"⚙ 样式"按钮弹出，视频区右下、控制条上方）：
    /// 字号缩放 / 颜色预设 / 描边 / 粗体 / 阴影 / 底部位置。
    ///
    /// **所有回调都是"只排队一条消息"的无捕获映射**（`cx.callback(|v: f64|
    /// PlayerMsg::SubtitleFontScale(v))`），样式构造收拢在 `update`。
    /// 旧实现把"克隆 style 快照 → 改字段 → `on_change.call(新 style)`"整段写在
    /// 捕获了快照的闭包里：`Callback` 的相等性靠 `Rc::ptr_eq`（捕获型闭包
    /// identity 恒为 None，`core/component/mod.rs` 的
    /// `ComponentContext::callback`（1033-1041 行）），每帧新建就每帧都不
    /// 相等 → 面板打开期间每个滑块/开关/色块每次重渲染都要重走一遍事件状态校对
    /// 与回调表替换（纯性能开销；播放页每 500ms 轮询重渲染，成本被放大）。
    /// 无捕获闭包带稳定 identity，帧间相等 → 这部分开销消失。
    fn subtitle_style_panel(&self, style: &SubtitleStyle, cx: &mut ViewContext<Self>) -> View {
        // 色块：`Border` + `on_tapped`（Tapped 路由事件）切换字幕主色。
        // 回调**必须用实例字段里预构造的那组**（`self.subtitle_color_cbs`）：
        // 每个色块都要捕获自己的色值 → 闭包天然是捕获型 → 只能靠"每帧 clone
        // 同一个 Rc"拿稳定 identity（理由同 `quality_combo`）。
        let color_cells: Vec<(String, View)> = SUBTITLE_COLOR_PRESETS
            .iter()
            .enumerate()
            .map(|(i, (rgba, name))| {
                let cur = style.primary_color_rgba == *rgba;
                let (r, g, b) = (
                    ((rgba >> 24) & 0xff) as u8,
                    ((rgba >> 16) & 0xff) as u8,
                    ((rgba >> 8) & 0xff) as u8,
                );
                let luma = 0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64;
                let fg = if luma > 150.0 {
                    Color {
                        a: 255,
                        r: 0x20,
                        g: 0x20,
                        b: 0x20,
                    }
                } else {
                    Color {
                        a: 255,
                        r: 0xff,
                        g: 0xff,
                        b: 0xff,
                    }
                };
                let cb = self.subtitle_color_cbs.get(i).cloned().unwrap_or_else(|| {
                    // 理论上不会发生（构造长度 = 预设长度）；兜底给一条什么都不做
                    // 的回调，绝不让渲染 panic。
                    cx.callback(|()| PlayerMsg::Noop)
                });
                let view: View = Border::new()
                    // 色块与面板里的按钮同一档（6px）：它是"按钮"性质的色卡
                    // （可点、有选中描边），不是浮层底板。
                    .corner_radius(Self::CONTROL_RADIUS_PX)
                    .background(Color { a: 255, r, g, b })
                    .padding(Thickness::uniform(4.0))
                    .border_brush(if cur {
                        Color {
                            a: 255,
                            r: 0xFB,
                            g: 0x72,
                            b: 0x99,
                        }
                    } else {
                        Color {
                            a: 0,
                            r: 0,
                            g: 0,
                            b: 0,
                        }
                    })
                    .border_thickness(Thickness::uniform(2.0))
                    .on_tapped(cb)
                    .content(text_block(*name).font_size(11.0).foreground(fg)).into();
                (format!("preset{i}"), view)
            })
            .collect();

        // 实时预览（字号/颜色/粗体直观反馈；描边/阴影 WinUI TextBlock 难表达）
        let (pr, pg, pb) = (
            ((style.primary_color_rgba >> 24) & 0xff) as u8,
            ((style.primary_color_rgba >> 16) & 0xff) as u8,
            ((style.primary_color_rgba >> 8) & 0xff) as u8,
        );
        let mut preview = text_block("预览：字幕文字效果")
            .font_size(14.0 * style.font_scale)
            .foreground(Color {
                a: 255,
                r: pr,
                g: pg,
                b: pb,
            });
        if style.bold {
            // 粗体是显式字重：`.font_weight(FontWeight::BOLD)`。
            preview = preview.font_weight(FontWeight::BOLD);
        }

        // 面板按钮：全部走无捕获映射（`cx.callback(|_| PlayerMsg::Xxx)`），
        // 跨帧 identity 稳定；点击语义与旧实现一致（关闭 / 开调色板 / 重置）。
        let close_btn: View = Self::panel_button(
            Button::new().on_click(cx.callback(|_: ()| PlayerMsg::SetStyleOpen(false))),
        )
        .content("✕").into();
        let custom_color_btn: View = Self::panel_button(
            Button::new().on_click(cx.callback(|_: ()| PlayerMsg::SetColorPickerOpen(true))),
        )
        .content("自定义…").into();
        let reset_btn: View = Self::panel_button(
            Button::new().on_click(cx.callback(|_: ()| PlayerMsg::ResetSubtitleStyle)),
        )
        .content("重置").into();
        let close2_btn: View = Self::panel_button(
            Button::new().on_click(cx.callback(|_: ()| PlayerMsg::SetStyleOpen(false))),
        )
        .content("关闭").into();

        let content = StackPanel::new()
            .spacing(10.0)
            // 内边距直接给 `StackPanel`（`StackPanel::padding` 在新版可用），
            // 不必再套一层 Border 撑内边距。
            .margin(Thickness::uniform(14.0))
            .children((
                // 标题行：字幕样式 + 关闭按钮
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(4.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        text_block("字幕样式")
                            .font_size(13.0)
                            .font_weight(FontWeight::BOLD),
                        text_block("").width(120.0),
                        close_btn,
                    )),
                // 字号（全局缩放）
                Self::style_slider_row(
                    "字号",
                    0.5,
                    2.0,
                    0.05,
                    style.font_scale,
                    |v| format!("{:.0}%", v * 100.0),
                    cx.callback(|v: f64| PlayerMsg::SubtitleFontScale(v)),
                ),
                preview,
                // 文本色：预设色块 + 自定义（ColorPicker 子视图任意选色）
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .children((
                        text_block("颜色")
                            .font_size(12.0)
                            .foreground(kit::text_secondary())
                            .width(44.0),
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(4.0)
                            .keyed_children(color_cells.into_iter().map(|(k, v)| KeyedView::new(k, v))),
                        custom_color_btn,
                    )),
                // 描边
                Self::style_slider_row(
                    "描边",
                    0.0,
                    8.0,
                    0.5,
                    style.outline_width,
                    |v| format!("{v:.1}"),
                    cx.callback(|v: f64| PlayerMsg::SubtitleOutlineWidth(v)),
                ),
                // 粗体
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        text_block("粗体")
                            .font_size(12.0)
                            .foreground(kit::text_secondary())
                            .width(44.0),
                        ToggleSwitch::new()
                            .is_on(style.bold)
                            .on_toggled(cx.callback(|on: bool| PlayerMsg::SubtitleBold(on))),
                    )),
                // 阴影
                Self::style_slider_row(
                    "阴影",
                    0.0,
                    8.0,
                    0.5,
                    style.shadow_depth,
                    |v| format!("{v:.1}"),
                    cx.callback(|v: f64| PlayerMsg::SubtitleShadowDepth(v)),
                ),
                // 底部位置
                Self::style_slider_row(
                    "位置",
                    0.0,
                    240.0,
                    4.0,
                    style.margin_vertical as f64,
                    |v| format!("{v:.0}"),
                    cx.callback(|v: f64| PlayerMsg::SubtitleMarginV(v)),
                ),
                // 底部按钮：重置默认 / 关闭
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .children((reset_btn, close2_btn)),
            ));
        Border::new()
            .corner_radius(Self::PANEL_RADIUS_PX)
            .background(kit::panel_bg())
            .width(300.0)
            .content(content).into()
    }

    /// 字幕文本色自定义选择子视图：拖动色相/饱和度/明度或输 HEX 即时应用
    /// （字幕实时变色）；"完成/✕"关闭回到样式面板。
    /// 弹幕无全局颜色（数据自带）不做选择。
    fn color_picker_view(&self, style: &SubtitleStyle, cx: &mut ViewContext<Self>) -> View {
        // 当前文本色（0xRRGGBBAA）→ Color（新版 `Color { a, r, g, b }` 字面量）；
        // 取色器为 `ColorPicker::new().color(c).on_color_changed(|c: Color| ..)`
        // （回调收到 `Color`，字段直读）。
        let rgba = style.primary_color_rgba;
        let argb = Color {
            a: (rgba & 0xff) as u8,
            r: ((rgba >> 24) & 0xff) as u8,
            g: ((rgba >> 16) & 0xff) as u8,
            b: ((rgba >> 8) & 0xff) as u8,
        };
        // 同 `subtitle_style_panel`：全部改为无捕获映射，样式构造在 update 里做。
        let reset_btn: View = Self::panel_button(
            Button::new().on_click(cx.callback(|_: ()| PlayerMsg::ResetSubtitleStyle)),
        )
        .content("重置").into();
        let done_btn: View = Self::panel_button(
            Button::new().on_click(cx.callback(|_: ()| PlayerMsg::SetColorPickerOpen(false))),
        )
        .content("完成").into();
        let picker: View = ColorPicker::new()
            .color(argb)
            .on_color_changed(cx.callback(|c: Color| PlayerMsg::SubtitleColorRgba(c)))
            .into();
        Border::new()
            .corner_radius(Self::PANEL_RADIUS_PX)
            .background(kit::panel_bg())
            .padding(Thickness::uniform(14.0))
            .content(
                StackPanel::new()
                    .spacing(10.0)
                    .children((
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(4.0)
                            .vertical_alignment(VerticalAlignment::Center)
                            .children((
                                text_block("字幕颜色")
                                    .font_size(13.0)
                                    .font_weight(FontWeight::BOLD),
                                text_block("").width(140.0),
                                Self::panel_button(Button::new().on_click(
                                    cx.callback(|_: ()| PlayerMsg::SetColorPickerOpen(false)),
                                ))
                                .content("✕"),
                            )),
                        picker,
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(8.0)
                            .children((reset_btn, done_btn)),
                    )),
            ).into()
    }

    /// 弹幕样式调节面板（控制条"弹幕样式"按钮弹出）：字号 / 透明度 / 描边 /
    /// 阴影。B站弹幕无全局颜色（每条弹幕颜色由数据自带），样式只覆盖外观。
    ///
    /// 回调纪律同 `subtitle_style_panel`：**全部无捕获映射**（`cx.callback(|v|
    /// PlayerMsg::DanmakuFontSize(v))`），样式构造收拢到 `update`。
    /// Erika `set_danmaku_config` 增量应用：字号变化 Layout 重建、透明/描边
    /// PaintOnly 刷新、相同配置零开销。
    fn danmaku_style_panel(&self, style: &DanmakuStyle, cx: &mut ViewContext<Self>) -> View {
        // 阴影样式下拉：无/柔和/中等/强（对应 Erika DanmakuShadowStyle code 0-3）
        // `ComboBox` 条目走 `.items_source(..)`；`selected_index` 是 `usize` 的
        // `Option`（clamp 保证 0..=3）；`on_selection_changed` 回调
        // `Option<usize>` → 用 `filter(0..=3)` 保住旧的 `(0..=3).contains` 守卫。
        let shadow_items: [&str; 4] = ["无", "柔和", "中等", "强"];
        let shadow_idx = style.shadow.clamp(0, 3) as usize;
        let shadow_combo: View = ComboBox::new()
            // 圆角同上：显式 6px，理由与依据见 `control_corner`。
            .corner_radius(Self::CONTROL_RADIUS_PX)
            .items_source(shadow_items)
            .selected_index(Some(shadow_idx))
            .on_selection_changed(cx.callback(|idx: Option<usize>| {
                match idx.filter(|i| (0..=3).contains(i)) {
                Some(i) => PlayerMsg::DanmakuShadowDepth(i as i32),
                None => PlayerMsg::Noop,
                }
            }))
            .into();

        let close_btn: View = Self::panel_button(
            Button::new().on_click(cx.callback(|_: ()| PlayerMsg::SetDanmakuStyleOpen(false))),
        )
        .content("✕").into();
        let reset_btn: View = Self::panel_button(
            Button::new().on_click(cx.callback(|_: ()| PlayerMsg::ResetDanmakuStyle)),
        )
        .content("重置").into();
        let close2_btn: View = Self::panel_button(
            Button::new().on_click(cx.callback(|_: ()| PlayerMsg::SetDanmakuStyleOpen(false))),
        )
        .content("关闭").into();

        let content = StackPanel::new()
            .spacing(10.0)
            .children((
                // 标题行：弹幕样式 + 关闭按钮
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(4.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        text_block("弹幕样式")
                            .font_size(13.0)
                            .font_weight(FontWeight::BOLD),
                        text_block("").width(140.0),
                        close_btn,
                    )),
                // 字号（CSS px，Erika 默认 30）
                Self::style_slider_row(
                    "字号",
                    12.0,
                    60.0,
                    1.0,
                    style.font_size,
                    |v| format!("{v:.0}"),
                    cx.callback(|v: f64| PlayerMsg::DanmakuFontSize(v)),
                ),
                // 透明度
                Self::style_slider_row(
                    "透明",
                    0.1,
                    1.0,
                    0.05,
                    style.opacity,
                    |v| format!("{:.0}%", v * 100.0),
                    cx.callback(|v: f64| PlayerMsg::DanmakuOpacity(v)),
                ),
                // 描边
                Self::style_slider_row(
                    "描边",
                    0.0,
                    4.0,
                    0.5,
                    style.outline_width,
                    |v| format!("{v:.1}"),
                    cx.callback(|v: f64| PlayerMsg::DanmakuOutlineWidth(v)),
                ),
                // 阴影（无/柔和/中等/强）
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        text_block("阴影")
                            .font_size(12.0)
                            .foreground(kit::text_secondary())
                            .width(44.0),
                        shadow_combo,
                    )),
                // 底部按钮：重置默认 / 关闭
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .children((reset_btn, close2_btn)),
            ));
        Border::new()
            .corner_radius(Self::PANEL_RADIUS_PX)
            .background(kit::panel_bg())
            .width(300.0)
            .padding(Thickness::uniform(14.0))
            .content(content).into()
    }

    /// 发弹幕弹窗输入：输入框 + 发送/取消（浮在控制条上方）。
    /// Enter 发送：加速键挂在容器 Grid 上，仅弹窗挂载（打开）时生效，
    /// 关闭即卸载不拦截其他输入。发送成功由 `send_danmaku` 内收起弹窗。
    ///
    /// 新版 API 对照（迁移要点，非能力缺口）：
    /// - `KeyboardAccelerator::new(VirtualKey::Enter, ..)` →
    ///   `KeyAccelerator::new(AcceleratorKey::Enter, AcceleratorModifiers::None, ..)`
    ///   包成 `KeyAccelerators::new([..])` 挂到 `Grid::key_accelerators`（只有 Grid 有）。
    /// - `Button::subtle()` → 用 `ButtonStyle::Subtle` 的 `.style(..)`。
    /// - `MutationState` 换成本地 `ReqState`；`Loading` → `.is_enabled(false)`。
    /// - 输入框**受控**：`.text(danmaku_input 的当前值)`，与 `composer_box`（评论/
    ///   回复框）同款。**这一条曾经写反过**，代价是整整两轮"修不好"——详见下面
    ///   `.text(..)` 那段注释。
    fn danmaku_input_panel(&self, cx: &mut ViewContext<Self>) -> View {
        let btn_text = match &self.danmaku_send_state {
            ReqState::Loading => "发送中…".to_string(),
            ReqState::Error(_) => "发送失败，重试".to_string(),
            _ => "发送".to_string(),
        };
        let loading = matches!(self.danmaku_send_state, ReqState::Loading);
        // 弹幕长度上限 100 字（B 站接口硬限制，比评论的 1000 严得多）。
        const DANMAKU_MAX_LEN: usize = 100;
        let danmaku_len = self.danmaku_input.lock().unwrap().trim().chars().count();
        // 空 / 超长时禁点发送：原来只有"请求中"才禁，空内容点下去是静默 return，
        // 界面毫无反馈（用户反馈"点了没反应"的同类问题）。
        let send_ok = !loading && danmaku_len > 0 && danmaku_len <= DANMAKU_MAX_LEN;
        // ⚠️⚠️ **`.text(..)` 是这个输入框能不能用的关键,不能删**。
        //
        // 症状（用户 2026-09-29 两次反馈）：打字时"字会一闪一闪的"、输不进完整
        // 一句、Enter 发送没反应、发送按钮一直是灰的。
        //
        // 机制：reactor 的 `TextBox.text` 是 `Property<String>`、默认 `""`。**不声明
        // 它，就等于每次 reconcile 都往原生框里推一个空串** —— 播放页每 500ms 一次
        // 轮询重渲染、每次 `DanmakuTyped` 又是一次重渲染，于是"敲一个字 → 推空 →
        // 原生 TextChanged("") → 再推空"的循环。实测日志（`%TEMP%\bili-rs-diag.log`）
        // 把这个循环看得一清二楚：
        //     DanmakuTyped 到达 len=1
        //     DanmakuTyped 到达 len=0     ← 46ms 后被清空
        //     DanmakuTyped 到达 len=3
        //     DanmakuTyped 到达 len=0     ← 50ms 后又被清空
        // 那一串 `len=0` 就是框被重置回空时原生派发的事件。`len` 永远回不到 1 以上
        // 累积 → `send_ok` 恒假 → 按钮恒灰；`danmaku_input` 恰好是空的时候按 Enter
        // → `send_danmaku` 静默 return。三个症状同源。
        //
        // **正确写法就是"受控输入框"**：`danmaku_input` 是唯一真源，`TextChanged`
        // 把它写回去，下一帧声明的就是用户刚敲的内容 —— 声明值与原生值一致，不再有
        // 空串可推。本项目另一个输入框（`composer_box` 评论/回复框）一直是这么写的，
        // 也一直是全项目唯一**打字正常**的 TextBox；弹幕框是唯一一个漏了 `.text(..)`
        // 的。
        //
        // 顺带删掉了原来的 `danmaku_input_rev` + `KeyedView` "发送后换 key 重建空框"
        // 那套 hack：它是为了绕开"声明值恒空"而存在的，一旦声明真值就没有存在的
        // 理由，而它**自己**正是"重建 TextBox → 丢焦点 → 打断 IME 候选"的那个坑
        // （`a169fac` 之前的注释记的就是这个）。清空输入现在只需要把
        // `danmaku_input` 置空，下一帧自动声明空串。
        //
        // 刻意**不**开 `accepts_return`：这个面板把 Enter 绑成"发送"（外层 Grid 的
        // key_accelerators），开了多行 Enter 会被 TextBox 吃掉、发送快捷键失效。
        // 弹幕本身也不需要分段，够宽的一行才是对的。
        let input: View = TextBox::new()
            .text(self.danmaku_input.lock().unwrap().clone())
            .placeholder_text("发个友善的弹幕见证当下…")
            // 输入回调：写 `danmaku_input` 由 update 的 DanmakuTyped 承担
            // （旧 on_danmaku_typed 闭包）。
            // ⚠️ 迁移：新版 `on_text_changed` 的载荷是 `Rc<str>`。
            .on_text_changed(cx.callback(|s: Rc<str>| PlayerMsg::DanmakuTyped(s.to_string())))
            // 320 → 480 DIP。用户反馈"弹幕输入框太小"：弹幕普遍是长句（一整首歌词、
            // 一次吐槽），320 一行只放得下十来个字，边打边被顶掉。480 在播放区
            // （视频区宽 ≥ 660）里仍留两侧余量，不会压到画面中心。
            .font_size(15.0)
            .padding(Thickness::new(12.0, 8.0, 12.0, 8.0))
            .width(480.0)
            .height(44.0)
            .into();
        // 内边距直接给 `StackPanel`（`StackPanel::padding` 在新版可用），
        // 不必再套一层 Border 只为了撑内边距。
        let row: View = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .margin(Thickness::uniform(10.0))
            // 垂直居中：输入框有 44 高、字高 12，两者在 Cross 轴上不齐
            // (Center) 会让字数与按钮都偏低，看着像没对齐。
            .vertical_alignment(VerticalAlignment::Center)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((
                input,
                // 字数：超长时用主色标红（`kit::accent`），不发请求、按钮也已禁点。
                View::from(caption(if danmaku_len > DANMAKU_MAX_LEN {
                    format!("{danmaku_len} 字 · 超出 {DANMAKU_MAX_LEN} 字")
                } else {
                    format!("{danmaku_len}/{DANMAKU_MAX_LEN}")
                })
                .foreground(if danmaku_len > DANMAKU_MAX_LEN {
                    kit::accent()
                } else {
                    kit::text_secondary()
                    }),
                ),
                Self::panel_button(
                    Button::new()
                        // 旧 `on_send` 闭包 = 读 danmaku_input + 写 pending + req+1；
                        // 新版 `send_danmaku` 已实现同一套（乐观回显 + 清输入 + 收弹窗）
                        // → 直接发 `PlayerMsg::SendDanmaku`。同样走**稳定回调**，
                        // 免得每帧重挂一次 `Click`（理由同 `danmaku_send_cb`）。
                        .is_enabled(send_ok)
                        .on_click(self.danmaku_send_cb.clone()),
                )
                .content(btn_text),
                // 旧 `button("取消").subtle()` → `ButtonStyle::Subtle`
                Self::panel_button(
                    Button::new()
                        .style(ButtonStyle::Subtle)
                        .on_click(cx.message(PlayerMsg::SetDanmakuInputOpen(false))),
                )
                .content("取消"),
            ))
            .into();
        // Enter 加速键：`key_accelerators` 只有 `Grid` 有 → 外层套一个单格 Grid
        //（visual 上等价：Grid 不引入内边距/间距，Border 直接填满该格）。
        //
        // ⚠️ 回调用**字段里的稳定那一个**（`danmaku_send_cb`），不是
        // `cx.message(..)` 现场造 —— 理由与机制见该字段的注释：现场造出来的是
        // 捕获型闭包 → 帧间永远判不等 → 引擎每帧 `revision += 1` → 原生侧每帧
        // `KeyboardAccelerators().Clear()` + 重挂。面板开着的时候这每 0.5s 一次，
        // 而这个 Grid 正是**输入框的祖先**。
        let panel: View = Border::new()
            .background(Color {
                a: 235,
                r: 0x1a,
                g: 0x1c,
                b: 0x22,
            })
            // 与控制条同一档（6px）：这个输入框就贴在控制条正上方，两者同屏。
            .corner_radius(Self::CONTROL_RADIUS_PX)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .content(row).into();
        Grid::new()
            .rows([GridLength::Star(1.0)])
            .columns([GridLength::Star(1.0)])
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .key_accelerators(KeyAccelerators::new([KeyAccelerator::new(
                AcceleratorKey::Enter,
                AcceleratorModifiers::None,
                self.danmaku_send_cb.clone(),
            )]))
            .children((panel,)).into()
    }

// ============================================================================
// _port_b.rs —— PlayerWindow 右侧栏 / 信息区 / 评论区 UI 迁移产出（子任务 B）
//
// 本文件内容整体属于 `impl PlayerWindow { .. }` 内部（**不要**再包 impl 头）——
// 它是从旧拆分文件合并进 `src/window/player.rs` 的。文件里除「辅助自由函数」一节外，
// 其余全部是 `PlayerWindow` 的方法。
//
// 旧 → 新 API 要点（迁移时逐条落实）：
// - `Element` → `View`；`Element::Empty` → `StackPanel::new().into()`。
// - `vstack/grid/hstack` → `StackPanel::new().children(..)` /
//   `Grid::new().children(..)` / `StackPanel::new().orientation(Horizontal)..`。
// - `border(child)` → `Border::new()...content(child)`（`.content()` 必须最后调用）。
// - `on_tapped(cb)` 仍在（Border/Grid/StackPanel/Button/Image/TextBlock 都有
//   Tapped 路由事件，按下与抬起在同一元素内才触发）→ 可点卡片/行/胶囊优先用
//   `Border::new()...on_tapped(cb)`；需要按下即响应或要指针坐标时才用
//   `on_pointer_released(move |_info: PointerEventInfo| ..)`。
// - `Button` 有 `background`/`foreground`/`padding`/`resource_overrides`（无
//   `corner_radius`/`border_thickness` 这类 Border 专属属性 → 圆角/描边走
//   `resource_overrides` 里的 `ControlCornerRadius` / `ButtonBorderBrush`）；
//   `Button::style(ButtonStyle::Accent/Subtle)` 承接旧的 `.accent()/.subtle()`。
// - 动态集合不能传 `Vec` 给 `children()` → `.keyed_children(iter.map(|(k, v)| (k, v)))`。
// - `Image::new_with_uri(u)` → `Image::new().source(u)`（返回 `Result<Image>`）。
// - `MutationState` → `ReqState<T>`（`is_success()` / `is_loading()` / `error()`）。
// - `.bold()` → `.font_weight(FontWeight::BOLD)`；`.wrap()` → `.text_wrapping(TextWrapping::Wrap)`；
//   `.selectable()` → `.is_text_selection_enabled(true)`。
// - `Thickness { left, top, right, bottom }` → `Thickness::new(l, t, r, b)`。
//
// ⚠️ 本文件**不**定义 `PlayerUiData`（由 `src/window/player.rs` 顶部提供，
// 由 `render_body` 构建后以 `&PlayerUiData` 传入）。本文件只读它的字段。
// ============================================================================

// ===================== impl PlayerWindow：信息区 / 右侧栏 =====================

/// 信息区：UP主（真实头像 + 关注按钮）、操作栏、简介。**只返回操作栏一层**。
///
/// 曾返回 `(操作栏, 浮窗层)`，那个"浮窗层"是给手搓收藏面板用的（遮罩 + 按字符
/// 宽度估算出来的锚点）。收藏面板改用挂在按钮上的原生 `Flyout` 后整层作废，
/// 连同 `est_btn_w` 估算链、`popup_anchor_x` 字段、`fav_open` 状态一起删除。
///
/// grid 定位由调用点用 `positioned(..)` 施加（`View` 上没有 `grid_row` /
/// `grid_column`）。
fn info_section(&self, cx: &mut ViewContext<Self>, data: &PlayerUiData) -> View {
    // 详情缺失（首帧/加载中/失败）：信息区无可渲染内容 → 空层。
    // 详情到达后 `update` 会重渲染，这里不必做占位（旧实现 detail 是必传参数，
    // 新版 `PlayerUiData.detail` 是 `Option` 快照）。
    let Some(detail) = data.detail.as_ref() else {
        return StackPanel::new().into();
    };
    // 是否已登录：未登录时禁用所有账户操作按钮（点赞/投币/收藏/分享/稍后再看/关注），
    // 避免点了才报"未登录"。登录后按钮立即可用。
    let logged_in = is_logged_in();
    // UP主头像：真实 up_face 圆形。Border 圆角会裁剪 Image 子内容（首页封面
    // 圆角已验证），radius=18 即完整圆形。face 缺失时回退灰色占位圆。
    // 旧 `.decode_width(96)`：新版 `Image::decode_width(96)` 同样只解码 96px
    //（头像显示 36px，2x 余量即可，避免整图解码）。
    //
    // 浮窗锚点：浮窗打开瞬间的按钮水平位置（估算 x）缓存在组件字段
    // `PlayerWindow::popup_anchor_x: Rc<Cell<(f64, f64)>>`（旧实现是
    // `cx.use_ref((0.0, 0.0))`）——浮窗打开期间按钮文案变化（如"收藏中…"→
    // "★ 已收藏"）不影响浮窗水平定位（避免跳动）；关闭时不清，下次打开重新记录。
    let face: View = if detail.up_face.is_empty() {
        Border::new()
            .width(36.0)
            .height(36.0)
            .background(kit::text_secondary())
            .corner_radius(18.0)
            .content(StackPanel::new()).into()
    } else {
        Border::new()
            .width(36.0)
            .height(36.0)
            .corner_radius(18.0)
            .content(
                Image::new()
                    .source(detail.up_face.clone())
                    .map(|img| {
                        // 头像显示 36px：只解码 96px（2x 余量），避免整图解码。
                        img.decode_width(96)
                            .stretch(Stretch::UniformToFill)
                            .width(36.0)
                            .height(36.0)
                            .into()
                    })
                    .unwrap_or_else(|_| View::from(StackPanel::new())),
            ).into()
    };
    // UP主行：头像 + 名字/统计 靠左，关注按钮靠右（grid 两列，中间 Star 弹性）。
    // 参考 B 站播放页：名字下是简介/统计，右侧是关注。整个头像+名字区域可点击
    // → 打开 UP 主空间窗口（user.space_info + 投稿列表）。
    //
    // ⚠️ 新 reactor 只在**具体控件类型**上开放 `grid_column` 等修饰：旧写法的
    // `hstack(..).on_tapped(..)` 返回 `Element`，不能再设 grid 位置 → 改为
    // `Border` 承载点击 + `grid_column(0)`（项目内 ui/page/search.rs 同款做法）。
    let up_mid = detail.up_mid;
    // UP 信息块：头像 + 名字 + 统计（用户反馈"UP 头像/名字和按钮放同一行，能省空间、
    // 给简介腾出更多地方"—— PiliPlus 就是这个排法）。
    //
    // **宽度必须可压缩**（`Star` 列 + 文本截断）：同行右侧要放下「关注 + 点赞 +
    // 投币 + 收藏 + 分享 + 稍后再看」6 个按钮，窄窗口（1120）时左列约 640 DIP，
    // 按钮实测约 420 DIP —— 剩下给 UP 信息的只有约 200 DIP。昵称/统计一旦超长就
    // 截断（`max_lines` + `TextTrimming`），**绝不允许把右侧按钮挤出窗口**
    // （reactor 的 `Auto` 列永不被压缩，见 `action_bar` 那段"宽度分级"的注释）。
    let up_row = Grid::new()
        .columns([GridLength::Auto, GridLength::Star(1.0)])
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Center)
            .children((Border::new()
                .grid_column(0)
                .horizontal_alignment(HorizontalAlignment::Left)
                .on_pointer_released(move |_info: PointerEventInfo| open_up_window(up_mid))
                .content(
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(8.0)
                        .horizontal_alignment(HorizontalAlignment::Left)
                        .children((
                            face,
                            StackPanel::new()
                                .spacing(2.0)
                                .horizontal_alignment(HorizontalAlignment::Left)
                                .children((
                                    text_block(&detail.up_name)
                                        .font_size(14.0)
                                        .font_weight(FontWeight::BOLD)
                                        .foreground(kit::text_primary())
                                        // 同行的关键约束：昵称可长可短，窄窗口下
                                        // **必须截断**（否则把右侧按钮顶出窗口）。
                                        .max_lines(1)
                                        .text_trimming(TextTrimming::CharacterEllipsis),
                                    // 同行只留一行统计：播放/弹幕/发布/在线挤成一行，
                                    // 超长同样截断。省下的一行正是"给简介腾空间"的来源。
                                    // 发布时间走记忆化（`fmt_pubdate` 要做一次时区换算，而它是整支
                                    // 视频的常量，详情区却每帧重算）。
                                    caption(format!(
                                        "{}播放 · {}弹幕 · {} 发布 · {} 人正在看",
                                        fmt_count(detail.view),
                                        fmt_count(detail.danmaku),
                                        pubdate_text_cached(&self.pubdate_text, detail.pubdate),
                                        fmt_count(detail.online)
                                    ))
                                    .foreground(kit::text_secondary())
                                    .max_lines(1)
                                    .text_trimming(TextTrimming::CharacterEllipsis),
                                    // 旧 `.selectable()` → `is_text_selection_enabled(true)`
                                    //（AV/BV 号可选中复制，方便分享/排查）
                                    text_block(format!(
                                        "AV{} · {}",
                                        detail.aid, detail.bvid
                                    ))
                                    .font_size(11.0)
                                    .is_text_selection_enabled(true)
                                    .foreground(kit::text_secondary())
                                    .max_lines(1)
                                    .text_trimming(TextTrimming::CharacterEllipsis),
                                )),
                        )),
                ),
        ));

    // 收藏到收藏夹面板（fav_open 时展开在操作栏下方）
    // has_fav（relation 查询已收藏）时按钮文案带"已收藏"，配合下方 accent 高亮
    // 收藏按钮文案。**不带 emoji**：`⭐` / `★` 是**彩色位图字形**，在一块单色 UI 里
    // 格格不入（用户反馈"图标要白色的、不要乱七八糟颜色"）。收藏状态由左侧那个
    // 单色 `SymbolIcon`（`Favorite` / `UnFavorite` 切换）+ accent 高亮表达，文案
    // 只留状态词与计数。
    let fav_btn_label = match &self.fav_add_state {
        ReqState::Loading => "收藏中…".to_string(),
        ReqState::Error(e) => err_summary(e),
        _ if self.has_fav => format!("已收藏 {}", fmt_count(detail.favorite)),
        _ => fmt_count(detail.favorite),
    };
    // 收藏浮窗内容（居中模态显示；参考 PiliPlus showFavBottomSheet + FavPanel）。
    // 打开时由下方 popup_overlay 承载，不再在操作栏下方展开占位区域。
    let fav_popup_content = {
        // **记忆化**（理由见 `fav_popup_cache` 字段注释）：内容只依赖"收藏夹表 +
        // 加载/错误态"，与每帧变化的播放状态无关。键没变就复用上次那份 `View`
        // （`View::clone` 只复制 `Rc`，O(1)），不再白建 N 个 `Button`。
        let key = FavPopupKey {
            folders_rev: self.fav_folders_rev.load(Ordering::Relaxed),
            state_rev: self.fav_state_rev.load(Ordering::Relaxed),
        };
        if let Some((cached_key, view)) = self.fav_popup_cache.borrow().as_ref()
            && *cached_key == key
        {
            view.clone()
        } else {
        let mut rows: Vec<View> = Vec::new();
        rows.push(
            text_block("收藏到收藏夹")
                .font_size(14.0)
                .font_weight(FontWeight::BOLD)
                .foreground(kit::text_primary())
                .into(),
        );
        // 加载中/失败/有列表三分支：加载态用渲染快照 `data.fav_loading`
        //（旧 `fav_load_state` 的等价物），失败原因仍取组件字段 `fav_state`
        //（快照里没有错误字符串）。
        if data.fav_loading {
            rows.push(
                text_block("加载收藏夹中…")
                    .foreground(kit::text_secondary())
                    .font_size(13.0)
                    .into(),
            );
        } else if let ReqState::Error(e) = &self.fav_state {
            rows.push(
                text_block(format!("加载失败: {}", e.trim()))
                    .foreground(kit::text_secondary())
                    .font_size(13.0)
                    .into(),
            );
        } else {
            // 收藏夹列表读取：Arc<Mutex<..>> 先取锁再克隆（锁不跨渲染分支持有）
            let folders: Vec<FavFolderModel> = {
                let guard = self.fav_folders.lock().unwrap();
                guard.clone()
            };
            // ⚠️ 每条收藏夹是一个 `Button`（新库无 MenuFlyout 便捷封装）；
            // keyed 子视图按收藏夹 id 复用（列表长度/顺序可能变）。
            let folder_rows: Vec<(String, View)> = folders
                .into_iter()
                .map(|f| {
                    let mid = f.id;
                    (
                        format!("fav-{mid}"),
                        Button::new()
                            .horizontal_alignment(HorizontalAlignment::Stretch)
                            .on_click(cx.callback(move |_| PlayerMsg::AddFav(mid)))
                            .content(format!("📂 {}", f.title))
                            .into(),
                    )
                })
                .collect();
            if folder_rows.is_empty() {
                rows.push(
                    text_block("暂无收藏夹")
                        .foreground(kit::text_secondary())
                        .font_size(13.0)
                        .into(),
                );
            } else {
                rows.push(
                    StackPanel::new()
                        .spacing(8.0)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .keyed_children(kit::keyed(folder_rows)).into(),
                );
            }
        }
        rows.push(
            Button::new()
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .on_click(cx.message(PlayerMsg::FavLoad))
                .content("↻ 刷新收藏夹").into(),
        );
        // ⚠️ 新版 `Button` 无 `font_size`（全库只有 TextBlock/RichTextBlock 有）
        // → "↻ 刷新收藏夹" 保持默认字号。
        // 内边距直接给 `StackPanel`（`StackPanel::padding` 可用）。
        let built: View = Border::new()
            .corner_radius(8.0)
            .background(kit::panel_bg())
            .width(240.0) // 固定宽度，浮窗尺寸稳定
            .content(
                StackPanel::new()
                    .spacing(8.0)
                    .margin(Thickness::uniform(12.0))
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .keyed_children(
                        rows.into_iter()
                            .enumerate()
                            .map(|(i, v)| KeyedView::new(format!("fav-row-{i}"), v)),
                    ),
            ).into();
        *self.fav_popup_cache.borrow_mut() = Some((key, built.clone()));
        built
        }
    };

    // 分享面板的**内容**（它不再是自绘浮窗：整块内容是挂在"分享"按钮上的原生
    // `Flyout` 的 content —— 位置由框架按真实控件几何计算，见分享按钮处注释）。
    // 布局参考 PiliPlus actionShareVideo 的对话框列表项；本地操作结果
    //（"已复制"之类）反馈到面板内文字。
    let share_popup_content = {
        // **记忆化**（理由同收藏浮窗）：内容只依赖 `share_feedback` 一个字段，
        // 而它平时是 `None`（没点过分享）。`None` 时整块内容是**常量**
        // （标题 + 4 个固定按钮），却每秒重建 5 次、每次 4 个 Button + 4 个
        // `format!` key。命中缓存时只克隆一个 `Rc`。
        let cache_hit: Option<View> = {
            let guard = self.share_popup_cache.borrow();
            match guard.as_ref() {
                Some((cached_fb, view)) if cached_fb == &self.share_feedback => Some(view.clone()),
                _ => None,
            }
        };
        if let Some(view) = cache_hit {
            view
        } else {
        let mut rows: Vec<View> = Vec::new();
        rows.push(
            text_block("分享")
                .font_size(14.0)
                .font_weight(FontWeight::BOLD)
                .foreground(kit::text_primary())
                .into(),
        );
        for (label, act) in [
            ("📋 复制链接", ShareAction::CopyLink),
            ("🕐 精确分享（当前时间）", ShareAction::CopyPrecise),
            ("📄 复制标题+链接", ShareAction::CopyText),
            ("🌐 浏览器打开", ShareAction::OpenBrowser),
        ] {
            // ⚠️ `Button` 无 `font_size` → 分享项保持默认字号。
            rows.push(
                Button::new()
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .on_click(cx.callback(move |_| PlayerMsg::ShareAction(act)))
                    .content(label).into(),
            );
        }
        if let Some(fb) = &self.share_feedback {
            rows.push(
                text_block(fb)
                    .foreground(kit::text_secondary())
                    .font_size(12.0)
                    .into(),
            );
        }
        let built: View = Border::new()
            .corner_radius(8.0)
            .background(kit::panel_bg())
            .width(240.0) // 固定宽度，浮窗尺寸稳定
            .content(
                Border::new().padding(Thickness::uniform(12.0)).content(
                    StackPanel::new()
                        .spacing(8.0)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .keyed_children(
                            rows.into_iter()
                                .enumerate()
                                .map(|(i, v)| KeyedView::new(format!("share-row-{i}"), v)),
                        ),
                ),
            ).into();
        *self.share_popup_cache.borrow_mut() =
            Some((self.share_feedback.clone(), built.clone()));
        built
        }
    };

    // ---- 浮窗层：锚定在收藏/分享按钮上方的浮窗 + 点击关闭遮罩 ----
    // 旧实现是全屏居中模态（透明 kit::card_bg() → "寂寞"空窗）。改为：浮窗内容
    // 不透明底板（kit::panel_bg()），Bottom 对齐到 info_section 底部 + margin_bottom
    // 使浮窗底贴在按钮上方（高度自适应向上展开，溢出到视频区由 Grid 不裁剪
    // 承载）；遮罩负 margin 扩大覆盖到上方视频区，点击关闭。浮窗与遮罩都在
    // 同一 grid：遮罩(z 中) 高于操作栏、浮窗(z 高) 高于遮罩可交互。
    // 遮罩只服务**收藏面板**了：分享面板已改用挂在按钮上的原生 `Flyout`，
    // 它的 light-dismiss（点空白关闭）由框架负责，不需要手搓遮罩层。
    // ⚠️ 收藏面板**不再有手搓浮窗层**：它已改用挂在收藏按钮上的原生 `Flyout`
    // （见操作栏里收藏按钮处）。连带删掉的还有一整条估算链：
    //   - `popup_mask`（手搓遮罩层：收藏面板专用，分享面板早就不用它了）；
    //   - `like_w` / `coin_w` / `cur_fav_x`（按字符数**估算**按钮宽度的水平锚点）；
    //   - `popup_anchor_bottom`（常量垂直锚点）；
    //   - `fav_floating`（拼 margin 的浮窗层）。
    // 这些全是**估算值**而非测量值，是"弹窗离按钮特别远"的直接成因 —— 用户
    // 截图里面板飘到视频区左上角，与按钮差了半个屏幕。原生 `Flyout` 按真实控件
    // 几何定位，这条估算链整体不再需要，也顺带解决了"按钮文案一变浮窗就跳"的
    // 问题（估算依赖文案宽度，原生定位不依赖）。
    //
    // 操作栏（点赞/投币/收藏/分享/稍后再看）的**统一圆角**。
    //
    // 这五个按钮此前都没有声明圆角，于是吃 WinUI 模板默认的
    // `ControlCornerRadius = 4px`；而同一窗口里控制条按钮是 6px
    // （`PlayerWindow::control_corner`）、卡片与浮层底板 8px、头像 50%。
    // 用户 2026-09-14 反馈"这几个按钮都是直角的，但分享和收藏按钮又是圆角的，
    // 并列放一排就很割裂"——差异不来自这一排内部，而来自**这一排与同页其它
    // 控件的圆角档位不同**。这里统一到控制条那一档（6px）。
    //
    // 已知相邻缺口：同排若有 `ComboBox`/`Slider`，它们的圆角**宿主设不了**
    // （reactor 只对 Button/ToggleButton/NavigationView 开放
    // `resource_overrides`，且这三个以外的控件没有 `corner_radius()`），
    // 需库侧统一形状 token，见 `docs/research/reactor-capability-audit.md` §1。
    let action_bar = Grid::new()
        // ⚠️ **两行**：第 0 行 = UP 信息 | 按钮组（同行），第 1 行 = 简介。
        //
        // 曾经这里是 `.rows([Star(1.0)])` **单行**，简介 Border 作为第三个子元素
        // 又没设 `grid_row` → reactor 的 `Grid` 用的是真 WinUI `RowDefinitions`，
        // 没定位的子元素一律落在 (0,0)，于是**简介与 UP 行、按钮行叠在同一格**，
        // 字压字（用户截图实锤："简介区域和信息区域会重叠、出现字符重叠"）。
        //
        // 修法不是"看着没重叠就完事"，而是**给行一个明确的名字**：任何新子元素
        // 都必须自己声明 `grid_row`，加错行会立刻看出来而不是静默叠上去。
        // `Auto` 行按内容取高，两行之和（见 `INFO_AREA_H_AT_1X` 的逐项预算）刚好装得下。
        .rows([GridLength::Auto, GridLength::Auto])
        .row_spacing(12.0)
        // ⚠️ **UP 信息与按钮同处第 0 行**（用户反馈"UP 头像/名字和按钮放同一行，能有效
        // 节省空间、给简介腾出更多地方"；PiliPlus 就是这个排法）。
        // 两列 `[Star, Auto]`：左边 UP 信息**可压缩**（昵称/统计各自 `max_lines(1)` +
        // 省略号），右边按钮组按内容宽、**永不被压**。这样窄窗口下被牺牲的永远是
        // 昵称，而不是操作按钮 —— 按钮被挤出窗口就是功能不可用。
        // 省下的一整行高度已折进 `INFO_AREA_H_AT_1X`（见该常量），简介区因此更高。
        .columns([GridLength::Star(1.0), GridLength::Auto])
        .column_spacing(10.0)
        .children((
            up_row,
            // 按钮组固定在第 2 列（`Auto` = 按内容宽、永不被压缩）。
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                        .spacing(8.0)
                        .grid_column(1)
                        .vertical_alignment(VerticalAlignment::Center)
                        .children((
                            // 关注/已关注（真实账号接口；操作中/失败反馈到文字）
                            // 旧 `.accent()`（仅"未关注"时高亮）→ `ButtonStyle::Accent`
                            // （未关注高亮、已关注回落默认），高亮语义保持不变。
                            //
                            // **从 `up_row` 的第 1 列挪到这里**（PiliPlus 同款排法）：
                            // 它本来是"UP 信息行右侧的一个按钮"，而那一行现在整体
                            // 变成了本 Grid 的第 0 列，右侧只剩按钮组这一格。放在
                            // 组内靠前 = 紧贴 UP 信息，语义与视觉都对。
                            {
                                // 三态显示（关注 / 已关注 / 已拉黑），全部以
                                // `/x/relation` 的服务端返回为准，见 `RelationAttribute`。
                                // 拉黑态禁用按钮而不是显示「＋ 关注」：拉黑中无法关注，
                                // 让用户点一个注定失败的按钮只会显得功能坏了。
                                let follow_label: String = match &self.follow_state {
                                    ReqState::Loading => "操作中…".to_string(),
                                    ReqState::Error(e) => err_summary(e),
                                    _ if self.follow_blocked => "已拉黑".to_string(),
                                    _ if self.followed => "已关注".to_string(),
                                    _ => "＋ 关注".to_string(),
                                };
                                let mut follow_btn = Button::new().style(if self.followed {
                                    ButtonStyle::Default
                                } else {
                                    ButtonStyle::Accent
                                });
                                follow_btn = follow_btn
                                    .vertical_alignment(VerticalAlignment::Center)
                                    .is_enabled(logged_in && !self.follow_blocked)
                                    .on_click(cx.message(PlayerMsg::ToggleFollow));
                                follow_btn.content(follow_label)
                            },
                            // 点赞：has_like（relation 查询）→ accent 高亮；点击 toggle（取消赞）
                            {
                                let mut like_btn = Button::new()
                                    .style(if self.has_like {
                                        ButtonStyle::Accent
                                    } else {
                                        ButtonStyle::Default
                                    })
                                    .resource_overrides(PlayerWindow::control_corner());
                                like_btn = like_btn
                                    .is_enabled(logged_in)
                                    // `on_click` 收 `Callback<()>`（无参事件），
                                    // 映射闭包必须自带动作：
                                .on_click(cx.callback(|_: ()| PlayerMsg::Action(PlayAction::Like)));
                                // 内容 = **单色 SymbolIcon + 纯计数**，不用 👍 emoji。
                                // emoji 是彩色位图字形，在单色 UI 里刺眼（用户反馈
                                // "图标要白色的"）；`SymbolIcon` 随 foreground 变色，
                                // 已赞时按钮是 Accent 样式，图标自动跟着变主色。
                                like_btn.content(action_btn_content(
                                    Symbol::Like,
                                    action_btn_label(
                                        PlayAction::Like,
                                        &self.action_req,
                                        &self.action_state,
                                        fmt_count(detail.like),
                                    ),
                                ))
                            },
                            // 投币：has_coin → accent 高亮（已投过币）
                            {
                                let mut coin_btn = Button::new()
                                    .style(if self.has_coin {
                                        ButtonStyle::Accent
                                    } else {
                                        ButtonStyle::Default
                                    })
                                    .resource_overrides(PlayerWindow::control_corner());
                                coin_btn = coin_btn
                                    .is_enabled(logged_in)
                                .on_click(cx.callback(|_: ()| PlayerMsg::Action(PlayAction::Coin)));
                                // 单色「币」图标 + 计数。**去掉"投币"两个字**：图标
                                // 本身已经说明了这是什么（和同一排的赞/收藏/分享一样），
                                // 文字反而把按钮撑宽、挤掉右侧空间。
                                // 已投过 → 主色（和 `has_coin` 的 Accent 高亮一致）。
                                coin_btn.content(action_btn_content_with_icon(
                                    coin_icon(if self.has_coin {
                                        kit::accent()
                                    } else {
                                        kit::text_secondary()
                                    }),
                                    action_btn_label(
                                        PlayAction::Coin,
                                        &self.action_req,
                                        &self.action_state,
                                        fmt_count(detail.coin),
                                    ),
                                ))
                            },
                            // 收藏到收藏夹：**原生 `Flyout` 锚定在这一颗按钮上**
                            // （真实接口 VideoFavoriteParams）。
                            //
                            // 与分享按钮同一套做法。此前这里是**手搓的绝对定位浮层**：
                            // x 靠 `est_btn_w` 按字符数**估算**按钮宽度、y 靠常量
                            // `popup_anchor_bottom`，两者都不是测量值 —— 用户反馈
                            // "点击收藏，弹窗距离按钮特别远、交互体验很差"（截图里
                            // 面板飘到视频区左上角，离按钮足有半个屏幕）。估算值
                            // 还会随窗口宽度和按钮文案继续漂。
                            //
                            // 换成 `Flyout` 后位置由框架按**真实控件几何**计算，
                            // 永远贴着按钮下沿。副作用（与分享一致，有意接受）：
                            // `Flyout` 无 `IsOpen` 读数/事件，所以面板开关不再进
                            // 宿主 state（`fav_open` / `ToggleFav` 随之删除），
                            // 关闭交还框架的 light-dismiss（点外面自动关）。
                            {
                                // 单色 `Favorite` / `UnFavorite` 图标随收藏状态切换
                                // （原来是 ⭐ / ★ 两个彩色 emoji，用户反馈"要白色的"）
                                let icon = if self.has_fav {
                                    Symbol::Favorite
                                } else {
                                    Symbol::UnFavorite
                                };
                                let content = action_btn_content(icon, fav_btn_label.clone());
                                let style = if self.has_fav {
                                    ButtonStyle::Accent
                                } else {
                                    ButtonStyle::Default
                                };
                                // ⚠️ **两种互斥形态，不能同时挂**（用户反馈的逻辑错误）：
                                //   未收藏 → 弹收藏夹面板选夹收藏；
                                //   已收藏 → **直接取消收藏**，不再弹面板。
                                // 此前无论收藏与否都只挂 `Flyout`，于是"已收藏再点"
                                // 又弹出收藏夹列表让用户选一个 —— 语义完全反了：
                                // 用户想的是取消，界面却在问"要存到哪个夹"。
                                //
                                // 取消需要知道"从哪个夹移除"，而 relation 查询只给
                                // 布尔值，所以靠 `fav_can_remove_directly()` 判定
                                // 是否已探明位置。**探明不了就退回面板**（让用户自己
                                // 挑要移除哪个），绝不"点了没反应"。
                                //
                                // ⚠️ `content` / `on_click` / `flyout_with` 都**消费**
                                // `Button`（返回 `View` 或 `AttachedView<Button>`），
                                // 所以三者必须各自从**新建的 Button** 出发，
                                // 不能先 `.content()` 再补点击 —— 那时类型已经是 `View`。
                                // 两支类型必须一致（`if/else` 求同）：`on_click` 链
                                // 得到 `View`，`flyout_with` 链得到
                                // `AttachedView<Button>` —— 显式都转成 `View`。
                                let btn: View = if self.fav_can_remove_directly() {
                                    let label = match &self.fav_remove_state {
                                        ReqState::Loading => "取消中…".to_string(),
                                        ReqState::Error(e) => err_summary(e),
                                        _ => fav_btn_label,
                                    };
                                    // ⚠️ 链序有硬约束：`content` 与 `on_click`
                                    // **各自都会消费 `Button`**（返回 `View`），所以
                                    // `is_enabled` 夹在中间是唯一能同时生效的顺序；
                                    // `content` 放最后（在 `on_click` 之后）就变成
                                    // 对 `View` 调 `content` —— 编译报
                                    // "no method named `content` on `View`"。
                                    Button::new()
                                        .style(style)
                                        .resource_overrides(PlayerWindow::control_corner())
                                    .is_enabled(logged_in && !self.fav_remove_state.is_loading())
                                        .on_click(cx.message(PlayerMsg::RemoveFav))
                                        .content(action_btn_content(icon, label))
                                        .into()
                                } else {
                                    // 同样受上面的链序约束：`flyout_with` 必须最后。
                                    Button::new()
                                        .style(style)
                                        .resource_overrides(PlayerWindow::control_corner())
                                        .is_enabled(logged_in)
                                        .content(content)
                                        .flyout_with(
                                        Flyout::rich(fav_popup_content)
                                            .placement(FlyoutPlacement::BottomEdgeAlignedLeft),
                                        )
                                        .into()
                                };
                                btn
                            },
                            // 分享：**原生 `Flyout` 锚定在这一颗按钮上**。
                            //
                            // 旧实现是手搓的绝对定位浮层：x 靠"按字符宽度估算按钮
                            // 宽度"（`est_btn_w`）、y 靠常量 `popup_anchor_bottom`，
                            // 两者都不是测量值。用户 2026-09-14 反馈"点击分享按钮，
                            // 这个弹窗都飞到上面去啦，很远的地方"——估算出来的 y
                            // 比真实按钮顶高出约 60px，且随窗口高度与按钮文案变化
                            // 继续漂。换成 `Flyout` 后位置由框架按**真实控件几何**
                            // 计算，不再依赖估算。
                            //
                            // 副作用（有意接受）：`Flyout` 没有 IsOpen 读数/事件，
                            // 因此面板开关不再进宿主 state（`share_open` 字段与
                            // `SetShareOpen` 消息已随之删除），遮罩也交还框架的
                            // light-dismiss。面板内各动作按钮点完不会自动收起
                            //（`Flyout` 的语义如此；`MenuFlyout` 才会自动关，
                            // 但菜单项拿不到图标且键位派发有坑，见审计报告 §5）。
                            // 分享：单色 Share 图标 + 计数（原来 🔗 是彩色 emoji）
                            Button::new()
                                .resource_overrides(PlayerWindow::control_corner())
                            .content(action_btn_content(Symbol::Share, fmt_count(detail.share)))
                                .flyout_with(
                                Flyout::rich(share_popup_content)
                                    .placement(FlyoutPlacement::BottomEdgeAlignedLeft),
                                ),
                            // 稍后再看：真实接口（historytoview add_toview）；mutation 状态反馈
                            Button::new()
                                .resource_overrides(PlayerWindow::control_corner())
                                .is_enabled(logged_in)
                                .on_click(cx.message(PlayerMsg::Toview))
                                .content(action_btn_content(
                                    Symbol::Favorite,
                                    match &self.toview_state {
                                        ReqState::Loading => "稍后再看…".to_string(),
                                        s if s.is_success() => "已加入".to_string(),
                                        ReqState::Error(e) => err_summary(e),
                                        _ => "稍后再看".to_string(),
                                    },
                                )),
                        )),
                    // 合集已并入右侧面板"合集"tab（竖直列表，条件显示）——此处不再放横条
                    // 简介：**独占第 1 行、跨两列**（`grid_column_span(2)`），固定高度 +
                    // 内部滚动。简介特别长时不撑爆左列 → 视频区域始终固定
                    // （PlayArea 在 grid Star 行，简介在 Pixel 行；行高锁死就不会挤压播放器）。
                    Border::new()
                        .grid_row(1)
                        .grid_column_span(2)
                        .corner_radius(8.0)
                        .background(kit::card_bg())
                        .padding(Thickness::uniform(12.0))
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .content(
                            ScrollViewer::new()
                                .height(desc_area_height())
                                .horizontal_alignment(HorizontalAlignment::Stretch)
                                .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
                                .content(
                                    text_block(if detail.desc.is_empty() {
                                        "该视频暂无简介"
                                    } else {
                                        &detail.desc
                                    })
                                    .text_wrapping(TextWrapping::Wrap)
                                    // 鼠标选中复制（旧 `.selectable()` → 新库改名）
                                    .is_text_selection_enabled(true)
                                    .foreground(kit::text_primary())
                                    .font_size(13.0)
                                    .horizontal_alignment(HorizontalAlignment::Stretch),
                                ),
                        ),
                ));

    // ⚠️ 曾经这里还有第二层返回 —— 手搓的"浮窗层"（遮罩 + 定位浮窗），
    // 供收藏面板使用。收藏面板改用原生 `Flyout` 后它整层都是空的，连带
    // `positioned(..)` 的两层定位一起删除。**函数现在只返回操作栏一层**。
    action_bar.into()
}

/// 右侧 tab 面板：相关视频 / 评论 / 播放列表 / 合集。tab 头 + 内容容器填满右列高度。
///
/// 列定位（`.grid_column(1)`）由调用点用 `positioned(..)` 施加。
fn side_panel(
    &self,
    cx: &mut ViewContext<Self>,
    data: &PlayerUiData,
) -> View {
    // 下面两个判据只需要**存在性与条数**，不需要实体。旧实现把整张分P 表与整份
    // 合集（`Vec<CollectionVideoModel>`，每项 3 个 String）各深拷贝一份，而
    // 真正的消费方 `collection_list` / `playlist_panel` 都自己从 `data.detail`
    // 再读一次 —— 这两份拷贝从头到尾没有任何消费者。100 集的合集 = 每次渲染
    // 白做 300+ 次 String 分配。改成只问"有没有 / 有几个"，UI 输出完全不变。
    let page_count = data.detail.as_ref().map_or(0, |d| d.pages.len());
    let has_collection = data.detail.as_ref().is_some_and(|d| d.collection.is_some());
    let active = self.active_tab;
    let content: View = if active == 0 {
        self.related_list(cx, data)
    } else if active == 1 {
        self.comment_section(cx, data)
    } else if active == 3 {
        // 合集 tab：仅在视频属于合集时可达（tab 头按条件渲染）
            if has_collection {
                self.collection_list(cx, data)
            } else {
                self.related_list(cx, data)
        }
        } else if page_count > 1 {
        self.playlist_panel(cx, data)
    } else {
        // 单 P 且停在播放列表 tab（tab 已隐藏）：回落相关视频
        self.related_list(cx, data)
    };
    // tab 头 Auto 行 + 内容 Star 行：内容填满右列剩余高度。
    // 不能用 vstack——StackPanel 主轴不拉伸，tab 内容高度会塌缩/溢出。
    let mut tabs: Vec<View> = vec![
        self.tab_button(cx, 0, "相关视频", active == 0),
        self.tab_button(cx, 1, "评论", active == 1),
    ];
    // 播放列表 tab：仅多 P（>1）时显示——单 P 视频没有"列表"可言（用户反馈）
    if page_count > 1 {
        tabs.push(self.tab_button(cx, 2, "播放列表", active == 2));
    }
    // 合集 tab 条件显示：单视频/不在合集内 → 无此 tab
    if has_collection {
        tabs.push(self.tab_button(cx, 3, "合集", active == 3));
    }
    // tab 头是动态集合（`Vec<View>`，随分P/合集有无变化）→ 不能用 `children`
    //（只吃静态形状），也不能 `keyed_children`（需要稳定 key）→ 用
    // `View::keyed_fragment` 包一层：key 为 tab 下标（顺序固定，稳定）。
    // ⚠️ 必须用**横向 StackPanel**承载：`keyed_fragment` 是一个"片段"（内含多个
    // tab），放进没有列定义的 `Grid` 时所有 tab 会被塞进**同一个单元格**而完全
    // 重叠（用户反馈"评论 / 相关视频两个 tab 叠在一起"）。StackPanel 会把片段的
    // 子元素依次横向排开（`ui/page/search.rs` 的 tab 条同款写法）。
    let tabs_row: View = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .horizontal_alignment(HorizontalAlignment::Left)
        .grid_row(0)
        .keyed_children(
            tabs.into_iter()
                .enumerate()
                .map(|(i, v)| KeyedView::new(format!("tab{i}"), v)),
        ).into();
    // content 是 if-else 分支产物（已经是 `View`）：包一层 border
    // 获得具体类型再设 grid 位置（新 reactor 只在具体控件类型上开放修饰）。
    // **必须水平 Stretch**：默认 border 宽度=内容宽，评论长行/操作行超
    // 360 列时溢出右缘被窗口裁切、wrap 因无界宽失效（用户截图实锤）。
    let content_row = Border::new()
        .grid_row(1)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(content);
    // 列定位（`.grid_column(1)`）由调用点用 `positioned(..)` 施加；
    // `vertical_alignment(Stretch)` 让 tab 内容填满右列剩余高度。
    Grid::new()
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .rows([GridLength::Auto, GridLength::Star(1.0)])
        .row_spacing(8.0)
        .children((tabs_row, content_row))
        .into()
}

/// 相关视频列表（右侧 tab 内容；点击切换当前播放）。无标题——tab 头已标明。
fn related_list(&self, cx: &mut ViewContext<Self>, data: &PlayerUiData) -> View {
    // 详情缺失 → 空列表（详情到达后重渲染）
    let Some(detail) = data.detail.as_ref() else {
        return StackPanel::new().into();
    };
    // **记忆化**（理由见 `related_cache` 字段注释）：本函数每次整窗重建都跑
    // （播放稳态 3 次/秒），而它要建 20~40 张卡、每张卡 ≥6 次 String 分配 +
    // 两个闭包。键没变就复用上次那份 `View`（clone 只复制 `Rc`，O(1)）。
    let key = RelatedCacheKey {
        detail_ptr: Arc::as_ptr(detail) as usize,
        hover: self.related_hover.clone(),
        related_len: detail.related.len(),
    };
    if let Some((cached_key, view)) = self.related_cache.borrow().as_ref()
        && *cached_key == key
    {
        return view.clone();
    }
    let built = self.related_list_build(cx, detail);
    *self.related_cache.borrow_mut() = Some((key, built.clone()));
    built
}

/// [`Self::related_list`] 的实际构建（无缓存；调用方负责记忆化）。
fn related_list_build(
    &self,
    cx: &mut ViewContext<Self>,
    detail: &crate::model::VideoDetailModel,
) -> View {
    // ⚠️ **keyed key 必须唯一且非空，否则整个应用退出** —— 这不是"某张卡片
    // 显示不出来"那种小事：reactor 在**运行期**发现重复 key 会走它自己的
    // `app/mod.rs` 兜底 `exit_ui_thread()`，**整个应用直接退出**；声明期
    // （同一次声明里重复）则拒绝整棵声明并 shutdown 该窗口的 pump。
    //
    // 相关视频列表原本直接拿 bvid 当 key，既不校验非空也不去重——B 站返回的
    // 列表里 bvid 重复或为空并不罕见（评论区那边专门做过 rpid 去重、并把这
    // 个后果写进了注释，这里漏了）。两道防线：
    //   ① 数据侧（根治）：过滤空 bvid + 按 bvid 去重，保留首次出现；
    //   ② key 侧：`stable_hover_key(bvid)` = bvid 本身 —— 唯一性与非空由 ①
    //      保证；**不掺列表位置**（掺索引会让列表项增删时后段 key 全变，
    //      控件重建、hover 状态跟着抖，见下方卡片处的注释）。
    let mut seen: HashSet<String> = HashSet::new();
    let cards = detail.related.iter().enumerate().filter_map(|(_, item)| {
        // 先把要用的字段取成局部量：闭包会整体捕获 `item`，与同一表达式里
        // 其它元素对 `item` 的字段借用会冲突（先克隆最稳）。
        let bvid = item.bvid.clone();
        if bvid.is_empty() || !seen.insert(bvid.clone()) {
            return None;
        }
        let cover = item.cover.clone();
        let title = item.title.clone();
        let duration_secs = item.duration_secs;
        let view = item.view;
        let hovered = card_hovered(self.related_hover.as_deref(), &bvid);
        Some(KeyedView::new(
            // 数据侧去重（见上方注释）已保证 bvid 在本列表内唯一且非空：
            // key 直接用 bvid（`stable_hover_key`），**不掺列表位置**——掺索引
            // 会让列表项增删时后段 key 全变（控件重建、hover 状态跟着抖），
            // 正是仓库记过的"索引漂移 → hover 高亮错位"坑。key 只用于
            // reconciler 复用原生控件，与业务语义无关。
            stable_hover_key(&bvid),
            Border::new()
                .corner_radius(8.0)
                .padding(Thickness::uniform(8.0))
                // hover「激活动画」：同 `ui/card.rs` 的唯一实现点
                //（`CardHover::hover_lift`：上浮 + 轻微放大，未 hover 显式回原位）
                .hover_lift(hovered)
                .on_tapped(cx.message(PlayerMsg::SetBvid(bvid.clone())))
                .on_pointer_entered(cx.callback({
                    let bvid = bvid.clone();
                    // `Fn` 约束：消息载荷里的 bvid 必须在闭包体内 clone
                    //（按值移入会让闭包退化成 `FnOnce`，编译不过）
                    move |_info: PointerEventInfo| PlayerMsg::SetRelatedHover {
                        bvid: bvid.clone(),
                        hovered: true,
                    }
                }))
                .on_pointer_exited(cx.callback({
                    let bvid = bvid.clone();
                    move |_info: PointerEventInfo| PlayerMsg::SetRelatedHover {
                        bvid: bvid.clone(),
                        hovered: false,
                    }
                }))
                .content(
                    Grid::new()
                        .columns([GridLength::Pixel(130.0), GridLength::Star(1.0)])
                        .column_spacing(8.0)
                        .children((
                            // `.decode_width(320)`：只解码 320px，配合 Stretch +
                            // 显式宽高（相关视频卡片封面显示 130x73）。
                            Image::new()
                                .source(cover)
                                .map(|img| {
                                    // 相关视频卡片封面显示 130x73：只解码 320px。
                                    img.decode_width(320)
                                        .stretch(Stretch::UniformToFill)
                                        .width(130.0)
                                        .height(73.0)
                                        .into()
                                })
                                .unwrap_or_else(|_| View::from(StackPanel::new())),
                            StackPanel::new()
                                .spacing(4.0)
                                .grid_column(1)
                                .children((
                                    // 标题 STAR 列有界宽：2 行上限省略号截断 + 悬停看全名
                                    row_title(&title, 13.0, kit::text_primary(), true, None, true),
                                    caption(format!(
                                        "{} · {}播放",
                                        fmt_duration(duration_secs),
                                        fmt_count(view)
                                    ))
                                    .foreground(kit::text_secondary())
                                    .font_size(11.0),
                                )),
                        )),
                ),
        ))
    });

    Border::new()
        .corner_radius(8.0)
        .background(kit::card_bg())
        .padding(Thickness::uniform(12.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .content(
            // 卡片多时内部滚动；Stretch 填满右列剩余高度。内容根包 border 是为了
            // 给内容一个**显式宽度**。
            //
            // ⚠️ 这条注释此前写作"ScrollViewer 内容无界宽，vstack Stretch 也拿不到
            // 有界宽 → 卡片文本被右缘裁切"——**该说法已被实测否定**，不要再照抄：
            // reactor 的 `ScrollViewer` 没有任何测量/排布代码（`winui.toml` 里只有
            // 2 个属性 + 1 个事件），排布由 WinUI 的 `ScrollContentPresenter` 完成，
            // 而它的内容列**确是有界的**——`diag_row` 处用真实 WinUI 探针量到值列
            // 布局宽 330.0 DIP，且同一串文本在 314/300/224 DIP 的列里都正常折行。
            // 所以这层 border 的正当理由是"给内容定宽"，而不是"内容本来无界"。
            ScrollViewer::new()
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .vertical_alignment(VerticalAlignment::Stretch)
                .content(
                    Border::new()
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .content(
                            StackPanel::new()
                                .spacing(8.0)
                                .horizontal_alignment(HorizontalAlignment::Stretch)
                                .keyed_children(cards),
                        ),
                ),
        ).into()
}

/// 合集竖直列表（右侧面板"合集"tab）：标题 + 分集行（序号/标题/时长），
/// 当前集高亮。点击切换视频（on_switch_video → bvid 变化重走加载流程）。
fn collection_list(&self, cx: &mut ViewContext<Self>, data: &PlayerUiData) -> View {
    let Some(collection) = data.detail.as_ref().and_then(|d| d.collection.as_ref()) else {
        return StackPanel::new().into();
    };
    let current_bvid = self.bvid.clone();
    let rows = collection.videos.iter().enumerate().map(|(i, v)| {
        let is_cur = v.bvid == current_bvid;
        let bvid = v.bvid.clone();
        // 集标题：空标题回落"第 N 集"；先取成具名局部量——`format!(..).as_str()`
        // 的临时量活不过 `row_title` 的借用（E0716）。
        let title = if v.title.is_empty() {
            format!("第{}集", i + 1)
        } else {
            v.title.clone()
        };
        let duration_secs = v.duration_secs;
        // 标题进 STAR 列拿有界宽 → 省略号截断生效（原 hstack 无界宽，长标题水平溢出）
        // ⚠️ `Grid` 无 `padding` → 套 Border 提供 10/8/10/8 内边距。
        KeyedView::new(
            bvid.clone(),
            Border::new()
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .corner_radius(6.0)
                .background(if is_cur {
                    Color {
                        a: 40,
                        r: 0xFB,
                        g: 0x72,
                        b: 0x99,
                    }
                } else {
                        Color {
                            a: 0,
                            r: 0,
                            g: 0,
                            b: 0,
                        }
                })
                .on_tapped(cx.message(PlayerMsg::SetBvid(bvid.clone())))
                .content(
                    Border::new()
                        .padding(Thickness::new(10.0, 8.0, 10.0, 8.0))
                        .content(
                            Grid::new()
                                .columns([
                                    GridLength::Auto,
                                    GridLength::Star(1.0),
                                    GridLength::Auto,
                                ])
                                .column_spacing(10.0)
                                .children((
                                    text_block(format!("{}", i + 1))
                                        .font_size(12.0)
                                        .foreground(if is_cur {
                                            kit::text_primary()
                                        } else {
                                            kit::text_secondary()
                                        })
                                        .vertical_alignment(VerticalAlignment::Center)
                                        .grid_column(0),
                                    // `row_title` 返回 `View`（不能调 `grid_column`）
                                    // → 套单格 Grid 承载列定位。
                                    Grid::new()
                                        .columns([GridLength::Star(1.0)])
                                        .grid_column(1)
                                        .children((row_title(
                                            &title,
                                            13.0,
                                            if is_cur { kit::accent() } else { kit::text_primary() },
                                            false,
                                            None,
                                            false,
                                        ),)),
                                    text_block(fmt_duration(duration_secs))
                                        .font_size(11.0)
                                        .foreground(kit::text_secondary())
                                        .vertical_alignment(VerticalAlignment::Center)
                                        .grid_column(2),
                                )),
                        ),
                ),
        )
    });

    // 标题 Auto + 列表 STAR：列表高度受限才能滚动（用户反馈"合集右侧看不到
    // 滚动条、无法上下滚动"——scroll_viewer 在 vstack 里高度=内容撑出 STAR
    // 行被裁，滚动无触发）。
    let header: View = Border::new()
        .grid_row(0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            text_block(format!(
                "📚 {} · 共 {} 集",
                collection.title,
                collection.videos.len()
            ))
            .font_size(14.0)
            .font_weight(FontWeight::BOLD)
            .foreground(kit::text_primary()),
        ).into();
    let list: View = Border::new()
        .grid_row(1)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            ScrollViewer::new()
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .vertical_alignment(VerticalAlignment::Stretch)
                .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
                .content(
                    StackPanel::new()
                        .spacing(4.0)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .keyed_children(rows),
                ),
        ).into();
    Border::new()
        .padding(Thickness::uniform(8.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            Grid::new()
                .rows([GridLength::Auto, GridLength::Star(1.0)])
                .row_spacing(8.0)
                .children((header, list)),
        ).into()
}

/// 播放列表（分P 纵向列表，抄 PiliPlus 播放列表样式）。
///
/// 每行：P号 + 标题 + 时长，当前播放行高亮，点击切换分P。整个列表在
/// ScrollViewer 里滚动，放在侧栏"播放列表" Tab（一级一级分批查看）。
fn playlist_panel(&self, cx: &mut ViewContext<Self>, data: &PlayerUiData) -> View {
    let Some(detail) = data.detail.as_ref() else {
        return StackPanel::new().into();
    };
    let pages = &detail.pages;
    if pages.is_empty() {
        return StackPanel::new().into();
    }
    let current_cid = detail.current_cid;
    let white = Color {
        a: 255,
        r: 0xEE,
        g: 0xEE,
        b: 0xEE,
    };
    let rows = pages.iter().map(|p| {
        let cid = p.cid;
        let selected = current_cid == cid;
        let label = if p.title.is_empty() {
            format!("P{}", p.index)
        } else {
            format!("P{} {}", p.index, p.title)
        };
        // grid [Pixel(34), STAR, Auto]：标题 STAR 列有界宽 → 单行
        // 省略号 + 悬停 Tooltip（原 hstack 无界宽长标题溢出）
        // ⚠️ `Grid` 无 `padding` → 套 Border 提供 8 内边距。
        let row: View = Border::new()
            .corner_radius(6.0)
            .background(if selected {
                Color {
                    a: 255,
                    r: 0x33,
                    g: 0x33,
                    b: 0x3D,
                }
            } else {
                    Color {
                        a: 0,
                        r: 0,
                        g: 0,
                        b: 0,
                    }
            })
            .on_tapped(cx.message(PlayerMsg::SetPage(cid)))
            .content(
                Border::new().padding(Thickness::uniform(8.0)).content(
                    Grid::new()
                            .columns([
                                GridLength::Pixel(34.0),
                                GridLength::Star(1.0),
                                GridLength::Auto,
                            ])
                        .column_spacing(6.0)
                        .children((
                            text_block(format!("P{}", p.index))
                                .font_size(12.0)
                                .foreground(if selected {
                                    kit::accent()
                                } else {
                                    kit::text_secondary()
                                })
                                .vertical_alignment(VerticalAlignment::Center)
                                .grid_column(0),
                            Grid::new()
                                .columns([GridLength::Star(1.0)])
                                .grid_column(1)
                                .children((row_title(
                                    &label,
                                    12.0,
                                    white,
                                    false,
                                    Some(VerticalAlignment::Center),
                                    false,
                                ),)),
                            text_block(fmt_duration(p.duration_secs))
                                .font_size(10.0)
                                .foreground(kit::text_secondary())
                                .vertical_alignment(VerticalAlignment::Center)
                                .grid_column(2),
                        )),
                ),
            ).into();
        // key 用 cid：分P 顺序稳定，reconciler 按 cid 复用行控件
        KeyedView::new(format!("p{cid}"), View::from(row))
    });
    ScrollViewer::new()
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .content(
            StackPanel::new()
                .spacing(4.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .keyed_children(rows),
        ).into()
}

/// 结束推荐四格的内容总宽上限（DIP，不含外层面板 padding）。
///
/// 播放器区是 STAR 列自适应：宽度富余时（最大化 / 全屏）不封顶的话，
/// `Grid` 的两个 STAR 列会一路摊开，每张卡被拉成横贯全屏的"长条"——封面被压成
/// 薄带、标题挤成一行，看起来完全不像卡片。封顶后 2×2 田字格在任何窗口尺寸下
/// 都是同一个形状（用户要求：全屏也保持完整四格，不要被拉成长条）。
/// 窄于上限时不生效（`max_width` 只封顶不撑开），小窗口仍是两列自适应。
const ENDED_CARDS_MAX_W: f64 = 480.0;

/// 播放结束推荐横幅（叠加在播放器区）
/// 播放结束推荐（四格卡片网格，叠加在播放器区）。
///
/// 竖版卡片（封面+标题+播放量，参考首页 feed_card），2×2 网格——比横条能
/// 展示更多信息、可逐个看；相关视频不足 4 个时自动少列。
///
/// 旧签名 `(detail: &VideoDetailModel, _set_ended: SetState<bool>, on_switch)`
/// → 新版从 `&PlayerUiData` 快照取详情、`ended` 由 `PlayerMsg::SetEnded` 管，
/// 点击切换走 `PlayerMsg::SetBvid`。
fn ended_overlay(&self, cx: &mut ViewContext<Self>, data: &PlayerUiData) -> View {
    let Some(detail) = data.detail.as_ref() else {
        return StackPanel::new().into();
    };
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };
    // keyed key 唯一性同 `related_list`（重复 key 会让**整个应用退出**）：
    // 这里取前 4 条，空 bvid / 重复 bvid 同样要挡住；key = bvid 本身
    //（`stable_hover_key`，数据侧去重后唯一非空，不掺列表位置）。
    let mut seen: HashSet<String> = HashSet::new();
    let cards = detail
        .related
        .iter()
        .take(4)
        .enumerate()
        .filter_map(|(_, item)| {
            // 先把要用的字段取成局部量（闭包整体捕获 `item` 会与其它字段借用冲突）
            let bvid = item.bvid.clone();
            if bvid.is_empty() || !seen.insert(bvid.clone()) {
                return None;
            }
            let cover_uri = item.cover.clone();
            let title = item.title.clone();
            let view = item.view;
            let duration = fmt_duration(item.duration_secs);
            let hovered = card_hovered(self.ended_hover.as_deref(), &bvid);
        // 封面（grid 叠放：图片 + 右下角时长角标）
        // `.decode_width(360)`：只解码 360px，配合 Stretch + 显式高度。
        // 时长角标位置：外层 `Border::padding(6.0)` + 角标 Right/Bottom 对齐
        // 顶出右下角内缩（负 margin 也可行，这里沿用 padding 方案，与
        // ui/page/search.rs 时长角标同款）。
        let cover: View = Grid::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((
                Image::new()
                    .source(cover_uri)
                    .map(|img| {
                        // 结束横幅封面显示高度 96：只解码 360px。
                        img.decode_width(360)
                            .stretch(Stretch::UniformToFill)
                            .height(96.0)
                            .horizontal_alignment(HorizontalAlignment::Stretch)
                            .into()
                    })
                    .unwrap_or_else(|_| View::from(StackPanel::new())),
                Border::new()
                    .padding(Thickness::uniform(6.0))
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .vertical_alignment(VerticalAlignment::Bottom)
                    .content(
                        Border::new()
                            .background(Color {
                                a: 150,
                                r: 0,
                                g: 0,
                                b: 0,
                            })
                            .corner_radius(4.0)
                            .padding(Thickness::uniform(3.0))
                            .content(
                                text_block(&duration)
                                    .font_size(10.0)
                                    .foreground(white),
                            ),
                    ),
            )).into();
        Some((
            // 稳定 key（同 related_list：bvid 数据侧去重后唯一非空，不掺索引）
            stable_hover_key(&bvid),
            Border::new()
                .corner_radius(8.0)
                .background(Color {
                    a: 230,
                    r: 0x14,
                    g: 0x14,
                    b: 0x18,
                })
                .horizontal_alignment(HorizontalAlignment::Stretch)
                // hover「激活动画」：同 `ui/card.rs` 的唯一实现点
                .hover_lift(hovered)
                // ⚠️ 用**指针按下**而不是 `on_tapped`（2026-10-18）：
                // 用户实测"这 4 格点了没反应"，但**hover 高亮是正常的** —— 说明
                // 指针事件确实到达了卡片，卡住的是 `Tapped` 这个**手势**本身：
                // Tapped 要求 press→release 落在同一元素上且期间不被捕获/取消，
                // 而这个浮层位于"点视频区暂停"那套指针处理的下方，祖先一旦在
                // 按下时插手（捕获/标记已处理），手势就被取消了，Tapped 永不触发。
                // 指针事件是逐元素直接派发的，不受手势判定影响 —— 与 hover 同一条通路。
                // 注意载荷类型：`on_pointer_pressed` 要 `Callback<PointerEventInfo>`，
                // 不能直接给 `cx.message(..)`（那是 `Callback<()>`）。
                .on_pointer_pressed(cx.callback({
                    let bvid = bvid.clone();
                    move |_info: PointerEventInfo| PlayerMsg::SetBvid(bvid.clone())
                }))
                .on_pointer_entered(cx.callback({
                    let bvid = bvid.clone();
                    move |_info: PointerEventInfo| PlayerMsg::SetEndedHover {
                        bvid: bvid.clone(),
                        hovered: true,
                    }
                }))
                .on_pointer_exited(cx.callback({
                    let bvid = bvid.clone();
                    move |_info: PointerEventInfo| PlayerMsg::SetEndedHover {
                        bvid: bvid.clone(),
                        hovered: false,
                    }
                }))
                .content(
                    // 内边距直接给 `StackPanel`（`StackPanel::padding` 可用）。
                    StackPanel::new()
                        .spacing(4.0)
                        .margin(Thickness::uniform(8.0))
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .children((
                            cover,
                            text_block(&title)
                                .font_size(12.0)
                                .text_wrapping(TextWrapping::Wrap)
                                .foreground(white)
                                .horizontal_alignment(HorizontalAlignment::Stretch),
                            caption(format!("{}播放", fmt_count(view)))
                                .foreground(kit::text_secondary())
                                .font_size(10.0),
                        )),
                )
                .into(),
        ))
    });
    // 每列最多 2 个 → 2×2 四格；不足时少列
    let cols: Vec<(String, View)> = cards
        .collect::<Vec<(String, View)>>()
        .chunks(2)
        .enumerate()
        .map(|(i, chunk)| {
            (
                // **列 key 用列序号，不要用"首张卡的 bvid"**：旧写法
                // `chunk.first().map(..).unwrap_or_default()` 在 bvid 为空串时
                // 会产出空 key —— 两列同时为空就是重复 key → 整个应用退出。
                // 列 key 本来只需要"每列稳定且互不相同"，序号天然满足。
                format!("col-{i}"),
                StackPanel::new()
                    .spacing(8.0)
                    .grid_column(i as i32)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .keyed_children(
                        chunk.iter().map(|(k, v)| KeyedView::new(k.clone(), v.clone())),
                    )
                    .into(),
            )
        })
        .collect();
    let cols_len = cols.len();
    let cards_grid: View = if cols_len == 0 {
        StackPanel::new().into()
    } else {
        // ⚠️ 旧 `std::iter::repeat_n(GridLength::Star(1.0), cols_len)` 保持不变；
        //    列数按实际列数给（相关视频不足 4 → 少列）。列内卡片靠各自
        //    `StackPanel.grid_column(i)` 落列（Grid 未声明行：WinUI 会按需建行，
        //    每列只有 1 个 StackPanel 子项，不会出现 search.rs 那种同行重叠）。
        Grid::new()
            .columns(repeat_n(GridLength::Star(1.0), cols_len))
            .column_spacing(8.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .keyed_children(kit::keyed(cols)).into()
    };

    Border::new()
        .corner_radius(8.0)
        .padding(Thickness::uniform(16.0))
        .background(Color {
            a: 200,
            r: 0x10,
            g: 0x10,
            b: 0x14,
        })
        // 面板本身也别摊开：宽度富余时（最大化 / 全屏）封顶并居中，让"标题 + 四格"
        // 在视频区正中保持紧凑的一块，而不是横贯全屏的一条。
        //
        // 用 `Stretch` + `max_width` 而不是 `Center`：`Center` 会让面板按**内容的
        // 期望宽度**收缩——期望宽度又取决于 ScrollViewer 里 Grid 的自然宽度，
        // 于是面板宽度随内容浮动（窄窗口下四格被压扁）。`Stretch` + `max_width`
        // 的行为是确定的：宽度取可用宽与上限的较小值，宽于上限时居中
        // （同 `ui/page/settings.rs` 的 `CONTENT_MAX_W` 写法）。
        .max_width(ENDED_CARDS_MAX_W + 32.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Center)
        .content(
            StackPanel::new()
                .spacing(10.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    text_block("播放结束，看看这些")
                        .font_size(14.0)
                        .font_weight(FontWeight::BOLD)
                        .foreground(white),
                    // 四格最多两行、内容高度固定，**滚动条没有任何用途**。
                    // 旧实现套了个裸 `ScrollViewer`（滚动条默认 Auto），于是
                    // "内容比视口高 1px"（标题换行 / 视频区高度临界）也会冒出
                    // 一根竖滚动条——四张卡明明一次全览，却看起来像没放完。
                    // 竖向改成 `Disabled`：不滚动、也不显示滚动条；横向同理。
                    ScrollViewer::new()
                        .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
                        .vertical_scroll_bar_visibility(ScrollBarVisibility::Disabled)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .vertical_alignment(VerticalAlignment::Center)
                        .content(cards_grid),
                )),
        ).into()
}

// ===================== impl PlayerWindow：评论区 =====================

/// 评论区（M4 楼中楼）：一级评论列表 + 楼中楼下钻视图。
///
/// 纯渲染：数据与回调由播放窗口传入（全部来自 `&PlayerUiData` 快照）。
/// 列表区固定高度内部滚动——评论多时不撑爆窗口、视频区不被无限挤压。
///
/// **下钻视图**（PiliPlus/官方客户端同款）：点"查看 N 条回复"→ 整个面板内容
/// 替换为【← 返回栏 + 根评论置顶 + 回复列表】；回复独立懒加载，
/// 几十上百条的楼不撑爆主列表；返回键随时回到主评论区（主列表数据保留）。
fn comment_section(&self, cx: &mut ViewContext<Self>, data: &PlayerUiData) -> View {
    // ===== 下钻视图：某楼的回复详情（覆盖主评论区）=====
    if data.thread_open.is_some() {
        return self.thread_view(cx, data);
    }

    // ===== 主评论区 =====
    // ⚠️ if-else 分支产物统一 `.into()` 成 `View`（`children()` 元组要求同类型：
    //    TextBlock vs View 不统一 → 显式转）。
    let comment_title: View =
        text_block(format!("评论 · {}", fmt_count(data.comment_total)))
            .font_size(14.0)
            .font_weight(FontWeight::BOLD)
            .foreground(kit::text_primary())
            .into();
    let title_row = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(6.0)
        .children((
            comment_title,
            if data.comment_loading {
                // ⚠️ `ProgressRing` 的 width/height 要显式给（旧 `ProgressRing::indeterminate()`
                // 默认尺寸）；分支一 `Border`、分支二 `StackPanel::new().into()` 都是 `View`，
                // 否则 `children()` 元组里的 if-else 两分支类型不一致。
                Border::new()
                    .width(14.0)
                    .height(14.0)
                    .content(
                        ProgressRing::new()
                            .is_active(true)
                            .is_indeterminate(true)
                            .width(14.0)
                            .height(14.0),
                    )
                    .into()
            } else {
                // 两个分支都写 `.into()` 会让目标类型无从推断（E0283）→ 明确一侧。
                View::from(StackPanel::new())
            },
            // 排序切换：热度（默认）/ 时间（官方时序，最新在前）。切换即重置分页重拉
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(6.0)
                .children((
                    sort_chip(cx, "热度", data.comment_sort == 0, 0),
                    sort_chip(cx, "时间", data.comment_sort == 1, 1),
                )),
        ));

    // 顶部"发表评论"输入条（账号联动；发送中禁点，成功短暂显示 ✓）
    let send_btn_text = match &self.comment_send_state {
        ReqState::Loading => "发送中…".to_string(),
        s if s.is_success() => "✓ 已发送".to_string(),
        _ => "发送".to_string(),
    };
    let comment_input_value = {
        let guard = self.comment_input.lock().unwrap();
        guard.clone()
    };
    // 顶部发评论：与楼中楼回复**同一个面板**（`composer_box`）。原来这里是单行
    // TextBox + 发送，用户反馈"太小、没法写长评"；两处形态统一后，位置不同但手感
    // 一致，也不用维护两套排版。
    let top_input_ok = comment_len_ok(&comment_input_value) && !self.comment_send_state.is_loading();
    let top_input = composer_box(
        "发一条友善的评论…（Enter 换行）".to_string(),
        comment_input_value,
        cx.callback(|s: Rc<str>| PlayerMsg::CommentTyped(s.to_string())),
        cx.message(PlayerMsg::SendComment),
        // 发评论没有"取消"这个动作：清空输入框就是取消。
        None,
        send_btn_text,
        top_input_ok,
    );

    // 列表区填满右列剩余高度（tab 内容），内部滚动；加载失败/暂无/有内容
    // 切换时容器高度不变，不挤压左列播放器区。
    let inner: View = if data.comments.is_empty() {
        text_block(match &data.comment_error {
            // 显示具体原因（如"评论功能已关闭"/网络错误），不再笼统报失败
            Some(e) => format!("评论加载失败：{}", err_summary(e)),
            None => "暂无评论".to_string(),
        })
        .font_size(13.0)
        .foreground(kit::text_secondary())
        .into()
    } else {
        // **B 方案**：评论区改成单列 `ItemsRepeater`，由库按视口只构建可见评论。
        //
        // 能接上 repeater 的前提是上一步改造：`comment_item` /
        // `comment_like_button` 已从"读 `&self` 的方法"改成"接收
        // [`CommentRowState`] 快照的普通函数"——闭包只捕获 `Arc`/`HashSet`/`HashMap`
        // 的 clone（`'static` 满足），不再借用 `&self`。
        let row_state = std::sync::Arc::new(CommentRowState {
            reply_target: self.reply_target.clone(),
            expanded_comments: self.expanded_comments.clone(),
            reply_input: std::sync::Arc::clone(&self.reply_input),
            comment_like_overrides: self.comment_like_overrides.clone(),
            comment_like_inflight: self.comment_like_inflight.clone(),
        });
        let comments_rc = std::sync::Arc::new(data.comments.clone());
        let count = comments_rc.len();
        let key_of = {
            let comments = std::sync::Arc::clone(&comments_rc);
            // key 用 `rpid`（B 站评论唯一 id，稳定）：刷新/点赞后按 key 复用控件。
            move |i: usize| format!("c{}", comments[i].rpid)
        };
        // `comment_item` 只需要 `up_mid`（UP 徽章判定），不需要整个 `data`——
        // `PlayerUiData` 没有 `Clone`，捕获 `&PlayerUiData` 进 `'static` 闭包会
        // 撞 "borrowed data escapes outside of method"。
        let up_mid = data.detail.as_ref().map_or(0, |d| d.up_mid);
        let view_of = {
            let comments = std::sync::Arc::clone(&comments_rc);
            let state = std::sync::Arc::clone(&row_state);
            // `LocalSender` 是 `Clone + 'static` 的所有权句柄（`ViewContext` 本身
            // 带生命周期、进不了 `'static` 闭包）。`comment_item` 对 `cx` 的用法
            // 只有 `.callback()` / `.message()`，两者 `LocalSender` 都有。
            let sender = cx.sender();
            move |i: usize| PlayerWindow::comment_item(&state, &sender, &comments[i], up_mid)
        };
        StackPanel::new()
            .spacing(10.0)
            // 宽度撑满右列：ScrollViewer 内 vstack 默认宽度=内容，长评论的
            // text_block 因无界宽度不换行，撑出屏幕（用户反馈"字跑到屏幕外"）。
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((crate::ui::virtual_grid::repeater_column(
                count, 0, key_of, view_of,
            ),))
            .into()
    };
    // ScrollViewer 内容根 **必须用 border 包**：WinUI ScrollViewer 内容默认
    // 期望尺寸宽（unbounded），vstack 即使 Stretch 也拿不到有界宽 → 评论
    // 正文 wrap 失效、被右缘裁切（用户三连反馈）。border(content)
    // 在 ScrollViewer 中按 viewport 宽度约束子元素——wrap 才能生效。
    // **右 16px 边距**：垂直滚动条 ~12px 叠在内容右缘盖字（用户拍图实锤），
    // 内容区主动右缩，文本行终点永远落在滚动条内侧、互不接触。
    let inner_shell = Border::new()
        .padding(Thickness::new(0.0, 0.0, 16.0, 0.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(inner);
    let list = ScrollViewer::new()
        .grid_row(2)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .content(inner_shell);

    // 评论无限滚动 —— **已移除**。
    //
    // 原实现用 `ElementRef<ScrollViewer>` + `observe_scroll_offsets` 判「近底上升沿」
    // 排 `CommentAutoLoad`。本版界面库移除了滚动观察（`ScrollViewer` 既没有
    // `element_ref` 也没有任何滚动事件），触底触发源缺失；
    // `comment_scroll_ref` / `comment_scroll_armed` 暂时没有使用者。

        // 页脚：加载中 / 已到底 / 已达内存上限。
        //
        // **没有「加载更多评论」按钮了（2026-10-05 删）** —— 理由与
        // [`crate::window::up::load_footer`] 那条完全同构：翻页主路径已经**只剩**
        // 触底自动加载（见上方 `observe_scroll_offsets`），按钮是重复入口。
        //
        // 留着它反而有害，两个具体表现：
        // - 用户滚到底时它就在那儿，而触底**已经先触发过一次** → 同一次浏览里点它
        //   几乎总是"点了没反应"（已加载过 / `is_end` / 忙态让它失效）。它把
        //   "没有更多了"包装成"按钮坏了"。
        // - 它宣称能"兜底"，但真正需要兜底时（观察回调没触发）它**同样会失效**，
        //   所以它从来没兜住过一次故障 —— 与其留一颗不工作的保险，不如把保险修好：
        //   [`Self::on_comment_page`] 现在会解除滚动边沿标记，于是"评论不足一屏"
        //   也能连续自动填满。
    let footer: View = if data.comment_loading {
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(6.0)
            .children((
                View::from(
                    ProgressRing::new()
                        .is_active(true)
                        .is_indeterminate(true)
                        .width(12.0)
                        .height(12.0),
                ),
                // `.into()` 的目标类型由 `children` 的 `IntoViews` 推断不出来
                //（多个 `View` 候选）→ 显式 `View::from(..)`。
                View::from(caption("加载中…").foreground(kit::text_secondary())),
            ))
            .into()
    } else if !data.comments.is_empty()
        && data.comments.len() as u64 >= data.comment_total
    {
        caption("· 已到底 ·")
            .foreground(kit::text_secondary())
            .into()
    } else {
            // 什么都不渲染，但**保持元素存在**（空 `View`）以免页脚高度跳变。
            // 这里不留"加载更多"按钮：自动加载正在进行/即将进行，一颗按钮反而会
            // 让用户以为"不点就不加载"。
            // ⚠️ 双重 `.into()` 会让目标类型无从推断（E0282）→ 明确写成 `View`。
            View::from(StackPanel::new())
    };

    // 列表区要在"标题/输入/页脚"夹层中填满剩余高度才能真正滚动。不能用
    // vstack——StackPanel 主轴不拉伸，scroll_viewer 高度=内容高度，长评论时
    // 整体溢出被外层 STAR 行裁剪，底部被截断（用户反馈"只能显示屏幕高度"）。
    // 用 Grid [Auto, Auto, STAR, Auto]：列表进 STAR 行 → 高度受限 → 内部滚动。
    // 滚动到底自动加载见上方 `observe_scroll_offsets`（`list` 已绑 element_ref）。
    Border::new()
        .corner_radius(8.0)
        .background(kit::card_bg())
        .padding(Thickness::uniform(12.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .content(
            Grid::new()
                .rows([
                    GridLength::Auto,
                    GridLength::Auto,
                    GridLength::Star(1.0),
                    GridLength::Auto,
                ])
                .row_spacing(8.0)
                .children((
                    // `title_row` / `top_input` 都是 `View`（不能调 `grid_row`）
                    // → 各套一层单格 Grid 承载行定位。
                    Grid::new()
                        .rows([GridLength::Star(1.0)])
                        .grid_row(0)
                        .children((title_row,)),
                    Grid::new()
                        .rows([GridLength::Star(1.0)])
                        .grid_row(1)
                        .children((top_input,)),
                    list,
                    // footer 是 View 分支产物：包一层 border（无视觉）获得
                    // 具体类型才能设 grid_row（注释见 side_panel 同款处理）
                    Border::new().grid_row(3).content(footer),
                )),
        ).into()
}

/// ===== 楼中楼下钻视图 =====
/// 【← 返回栏】+【根评论置顶】+【回复列表懒加载】。
/// 整体覆盖主评论区；返回键随时回到主评论列表（主列表数据保留不重拉）。
fn thread_view(&self, cx: &mut ViewContext<Self>, data: &PlayerUiData) -> View {
    let Some(root) = data.thread_open.as_ref() else {
        // 未下钻（不应到达）：回落主评论区
        return StackPanel::new().into();
    };
    let total = data.thread_total;
    // 回复条数取成局部量：下面 footer 判断 + 内层结构多次使用，避免嵌套借用
    let reply_len = data.thread_replies.len();
    let is_end = data.thread_is_end;
    let loading = data.thread_loading;
    // 楼根正文（已剥掉表情转义串）。剥完为空 = 这条楼根是纯表情评论，`soft_wrap_column`
    // 会返回空串、渲染出一个空的 21px 行——那种行在阅读上就是一条没内容的空白，
    // 所以下面正文块为空时整块跳过（表情图带照常显示）。
    let root_text = strip_emote_tokens(&root.message, &root.emotes).unwrap_or_default();
        let root_text: &str = root_text.as_ref();
    let reply_input_value = {
        let guard = self.reply_input.lock().unwrap();
        guard.clone()
    };

        // 返回栏：← 回主评论区 + 该楼总数。
        // **没有「加载更多回复」按钮了（2026-10-05 删）** —— 与主评论区同一条理由：
        // 滚动到近底会自动加载（见下方 `observe_scroll_offsets`），按钮是重复入口，
        // 而且滚到底时它必然已经失效过一次（自动加载先触发了）。真正需要兜底的
        // "回复不足一屏"由 [`Self::on_reply_page`] 解除滚动边沿标记来覆盖。
    let header = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(10.0)
        .children((
            Button::new()
                .style(ButtonStyle::Subtle)
                .on_click(cx.message(PlayerMsg::CloseThread))
                .content("← 返回评论"),
            View::from(
                text_block(format!(
                    "回复详情 · 共 {} 条",
                    fmt_count(total.max(reply_len as u64))
                ))
                .font_size(14.0)
                .font_weight(FontWeight::BOLD)
                .foreground(kit::text_primary()),
            ),
        ));

    // 根评论置顶卡片：同 comment_item 的版式，但无下钻入口；
    // 回复框 root=root.rpid, parent=0（直接回根）
    let root_rpid = root.rpid;
    let root_reply_open = self
        .reply_target
        .as_ref()
        .map(|(r, p, _)| *r == root_rpid && *p == 0)
        .unwrap_or(false);
    let root_card = Grid::new()
        .columns([GridLength::Auto, GridLength::Star(1.0)])
        .column_spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            // 楼根头像：`.decode_width(96)` 只解码 96px + 显式 32px 显示尺寸。
            Image::new()
                .source(root.avatar.clone())
                .map(|img| {
                    // 楼根头像显示 32px：只解码 96px（全尺寸解码浪费 ~100 倍）。
                    img.decode_width(96)
                        .stretch(Stretch::UniformToFill)
                        .width(32.0)
                        .height(32.0)
                        .into()
                })
                .unwrap_or_else(|_| View::from(StackPanel::new())),
            StackPanel::new()
                .spacing(6.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .grid_column(1)
                .children((
                    // 楼根昵称：次要色 + SEMI_BOLD（与主评论同款），后面可跟 LV 药丸
                    text_block(&root.uname)
                        .font_size(13.0)
                        .font_weight(FontWeight::SEMI_BOLD)
                        .foreground(kit::text_secondary()),
                    // 楼根正文：表情转义串同样先剥（楼根也是一条普通评论，能发表情），
                    // 剥完为空（纯表情）→ 正文整段不出现，只留表情图带。
                        text_block(soft_wrap_column(root_text, comment_text_columns()))
                    .font_size(COMMENT_BODY_FONT_SIZE)
                    .line_height(COMMENT_BODY_LINE_HEIGHT)
                    .text_wrapping(TextWrapping::Wrap)
                    .is_text_selection_enabled(true)
                    .foreground(kit::text_primary()),
                    // 楼根表情图带（`content.emote`）
                    comment_emote_strip(&root.emotes),
                    // 页脚：单色 Like 图标 + 计数 + 时间 + 回复（原来 👍 是彩色 emoji）
                    //
                    // 下面那两个 `caption` 都显式设了 `kit::text_secondary()`，所以计数和时间读得出；
                    // 而 `SymbolIcon` **没有** `foreground()` 可设（见 `action_btn_content`
                    // 的注释：reactor 未给继承型依赖属性生成 setter），只能继承主题前景
                    // ——所以白底上只有图标消失。统一由 `WindowTheme` 总开关解决。
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(8.0)
                        .vertical_alignment(VerticalAlignment::Center)
                        .children((
                            SymbolIcon::new().symbol(Symbol::Like),
                            caption(fmt_count(root.like.max(0) as u64))
                                .foreground(kit::text_secondary()),
                            caption(fmt_comment_time(root.ctime))
                                .foreground(kit::text_secondary()),
                            Button::new()
                                .style(ButtonStyle::Subtle)
                                .on_click({
                                    let uname = root.uname.clone();
                                    cx.callback(move |_| {
                                        PlayerMsg::OpenReply((root_rpid, 0, uname.clone()))
                                    })
                                })
                                .content("回复"),
                        )),
                    if root_reply_open {
                        reply_input_box(
                            &cx.sender(),
                            format!("回复 @{}", root.uname),
                            reply_input_value.clone(),
                        )
                    } else {
                        StackPanel::new().into()
                    },
                )),
        ));

    // 分隔线（根评论与回复列表之间）
    //
    // ⚠️ 原本是**白色 11% 透明**（`a: 28`），那是给深色底准备的。浅色主题下底是白的，
    // 白线画白底等于**完全看不见** —— 分隔线消失，整个回复区糊成一片。
    //
    // 改用 `kit::card_border()`：卡片边框那一套已经按浅/深主题各给一档
    // （浅色下是浅灰线、深色下是深灰线），正是「同一根线在两种主题下都读得出」。
    let divider: View = Border::new()
        .height(1.0)
        .background(kit::card_border())
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(StackPanel::new()).into();

    // 回复列表 + 底部状态（加载中 / 已到底）
    // 动态列表：不能传 `Vec` 给 `children()` → keyed 子视图按 rpid 稳定复用。
    let replies_fragment: View = if reply_len == 0 && !loading {
        text_block(if is_end { "暂无回复" } else { "" })
            .font_size(13.0)
            .foreground(kit::text_secondary())
            .into()
    } else {
        StackPanel::new()
            .spacing(10.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .keyed_children(
                data.thread_replies
                    .iter()
                    .map(|r| KeyedView::new(format!("r{}", r.rpid), self.comment_reply_item(cx, r, data))),
            ).into()
    };
    let thread_footer: View = if loading {
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(6.0)
            .children((
                View::from(
                    ProgressRing::new()
                        .is_active(true)
                        .is_indeterminate(true)
                        .width(12.0)
                        .height(12.0),
                ),
                View::from(caption("加载中…").foreground(kit::text_secondary())),
            ))
            .into()
    } else if is_end && reply_len > 0 {
        caption("· 已到底 ·")
            .foreground(kit::text_secondary())
            .into()
    } else {
        StackPanel::new().into()
    };

    let inner_shell = Border::new()
        .padding(Thickness::new(0.0, 0.0, 16.0, 0.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            StackPanel::new()
                .spacing(10.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                    .children((root_card, divider, replies_fragment, thread_footer)),
        );
    // 回复列表无限滚动：与主评论列表同款——`ElementRef<ScrollViewer>` +
    // `observe_scroll_offsets` 判"近底"上升沿 → 排 `ReplyAutoLoad` 拉下一页
    //（守卫在 update 里：加载中/已到底由 `fetch_replies` 挡）。
    // 回复列表无限滚动 —— **已移除**（同主评论列表：本版界面库无法观察滚动位置）。
    let list: View = Grid::new()
        .rows([GridLength::Star(1.0)])
        .grid_row(1)
        .children((ScrollViewer::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
            .content(inner_shell),)).into();
    Border::new()
        .corner_radius(8.0)
        .background(kit::card_bg())
        .padding(Thickness::uniform(12.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .content(
            Grid::new()
                .rows([GridLength::Auto, GridLength::Star(1.0)])
                .row_spacing(8.0)
                .children((positioned(header.into(), 0, None, None, None), list)),
        ).into()
}

/// 主评论区单条一级评论：头像 + 昵称 + 正文（可选中复制）+ 元信息 +
/// 操作行（回复 / 查看 N 条回复下钻）+ 回复输入框。
fn comment_item(
    state: &CommentRowState,
    sender: &LocalSender<PlayerMsg>,
    item: &CommentItem,
    // UP 徽章判定用的 up_mid（从 `data.detail` 算好传进来）。
    // ⚠️ 不传整个 `&PlayerUiData`：它没有 `Clone`，而 repeater 的渲染闭包要求
    // `'static` —— 捕获 `&PlayerUiData` 会撞 "borrowed data escapes"。
    up_mid: u64,
) -> View {
    let c = item;
    let rpid = c.rpid;
    // 先把要进闭包/要多次用到的字段取成局部量（`item` 仍被结构体各字段借用，
    // 直接把它 move 进闭包会与同一表达式里的字段借用冲突）。
    // `uname` / `avatar` 后面要进事件闭包、要多次用，取 owned；
        // `message` **不取 owned**（见下方注释，`strip_emote_tokens` 会从
        // `&c.message` 零分配借用），正文不再每条每帧白拷一遍。
        let uname = c.uname.clone();
        let avatar = c.avatar.clone();
        let ctime = c.ctime;
    let reply_count = c.reply_count;
    // 楼中楼下钻入口：只有存在回复才显示（"查看 N 条回复"）。无回复时
    // 只保留右侧"回复"按钮——避免两个"回复"按钮并列混淆（用户反馈）。
    // ⚠️ 旧 `.with_key(rpid)` 已删除 → 新版 key 由列表渲染侧 `keyed_children` /
    //    `KeyedView` 提供（`comment_section` 里已按 rpid 挂 key，reconciler 据此把
    //    同一 rpid 的节点复用成同一个 native 控件：**不被 remount**，头像位图与事件
    //    订阅都接着用，不重解码、不重挂。首页 feed_card 同款）。
    //    口径注意：复用的是"节点 ↔ 控件"的绑定，**不是"跳过 diff"** —— reactor 里
    //    没有 `can_skip_update` / "未变化子树跳过 reconcile" 这类机制，组件收到消息
    //    一律重跑 `view()` 并全量 reconcile。
    //
    // 「共 N 条回复」入口 `thread_btn` 在下面与赞按钮、属地一起构造（页脚同行）。
    // 本条评论的回复框（root=rpid, parent=0）
    let reply_is_open = state
        .reply_target
        .as_ref()
        .map(|(r, p, _)| *r == rpid && *p == 0)
        .unwrap_or(false);
    let reply_box: View = if reply_is_open {
        // **只在真正展开的那一条里取草稿**：旧写法在函数开头无条件 clone 一次
        // 全局 `reply_input`，而主评论列表上限 300 条、播放中每 500ms 必然重渲染
        // 一次 —— 用户每次敲键触发的重渲染都要做 300 次 String clone（全是白费，
        // 因为最多只有一条回复框是打开的）。
        let text = state.reply_input.lock().unwrap().clone();
        reply_input_box(sender, format!("回复 @{uname}"), text)
    } else {
        StackPanel::new().into()
    };
    // 属地：`reply_control.location` 归一成"纯属地值"。拿不到时（接口只回「IP属地：」
    // 前缀、或空串）就整段不出现，不留一个光秃秃的「IP 属地：」标签。
    //
    // **只写地名本身**，不带前缀——页脚本来就窄，前缀在稍窄的窗口里会被截成
    // 「IP 属」这种半截字（用户反馈"界面小一点就显示不全"）。
    let location = normalize_comment_location(&c.location).map(str::to_string);
    // 点赞：本地覆盖优先（用户刚点过），否则服务端值。`action == 1` 才是已赞
    // （2=已点踩），见 `api::comment::to_item`。
    // UP 徽章判定：`mid` 与本视频 up_mid 比对。接口给的是字符串 mid、解析失败落 0，
    // 0 不会等于任何真实 up_mid → 不会误标。
    // （`up_mid` 由调用方从 `data.detail` 算好传入，见函数签名说明）

    // 赞按钮：一级 / 二级评论**共用**同一份构造（`comment_like_button`）——
    // 曾经二级评论给的是"纯图标 + 纯文字"，看着像按钮却点不动（用户反馈
    // "只能看不能点，是个 bug"）。共用之后两边的乐观更新 / 失败回滚 / 连点去重
    // 行为保证一致，不会再出现"一级能赞、二级不能"这种半吊子状态。
    let like_button: View = PlayerWindow::comment_like_button(state, sender, c);

    // 头像：**可点开该评论者的 UP 空间**（走全站统一入口，与首页「我的」、视频作者、
    // 搜索结果同一个 `open_up_window`）。匿名评论者（`mid <= 0`）不给回调——接口
    // 没给 mid 时点开只会得到一个 mid=0 的空空间，比不响应更糟。
    //
    // 必须用 `Button` 拿点击区：`Image` / `Border` 都不是 `ButtonBase`，reactor 只
    // 给 `Button` 暴露了 `on_click`。`Style::Subtle` 去掉按钮自身的底色与边框，让
    // 它在视觉上仍然只是那张头像；圆角落在内层 `Border` 上（WinUI 的圆形裁剪要靠
    // `ControlTemplate`，reactor 未开放，所以用 4px 圆角近似，不为它造控件）。
    let avatar_view: View = match Image::new().source(avatar) {
        Ok(img) => img
            .decode_width(96)
            .stretch(Stretch::UniformToFill)
            .width(36.0)
            .height(36.0)
            .into(),
        // 未进缓存时降级为空，图片到位后的重渲染会把它换回真 `Image`——这是评论
        // 列表里唯一的结构性重排，reactor 靠 key 复用控件，不会整棵重建。
        Err(_) => StackPanel::new().into(),
    };
    let avatar_view: View = if c.mid > 0 {
        Button::new()
            .style(ButtonStyle::Subtle)
            .padding(Thickness::uniform(0.0))
            .on_click({
                let mid = c.mid as i64;
                sender.callback(move |_| PlayerMsg::OpenCommenterUp(mid))
            })
            .content(
                Border::new()
                    .corner_radius(CornerRadius::uniform(4.0))
                    .content(avatar_view),
            )
            .into()
    } else {
        avatar_view
    };

    // 「共 N 条回复」= **进整页**（官方客户端行为）。曾经做成"就地内联展开"（回复
    // 插在这条评论下面），用户反馈"嵌套展示很难受"：主列表被顶得七零八落、
    // 看不出自己还在第几条、内层和主评论长得一样容易误读。整页是楼根置顶 + 下方
    // 全是子评论 + 「← 返回评论」，层级一眼分明。收起由整页顶部那个「←」负责，
    // 这里**不做两态**（两态正是"点开后再点收不回去"的根源）。
    let thread_btn: View = if reply_count > 0 {
            // 只捕获 **rpid**，不克隆整条 `CommentItem`（6 个 String + 2 个 Vec）。
            // 旧实现为了构造一个 `'static` 闭包把整条评论深拷贝一遍：评论列表每次
            // 渲染对**每条有回复的**评论各拷一次（几百条 × 8+ 次堆分配），点击时
            // 还要再拷一次。`rpid` 是 `Copy` 的标量，闭包因此仍是 `'static` 且可 Clone。
            // 载荷改由 `open_thread` 用已有的 `comment_by_id` 从列表取回——同一份数据。
        HyperlinkButton::new()
                .on_click(sender.callback(move |_| PlayerMsg::OpenThread(rpid)))
            .content(
                text_block(format!(
                    "共 {} 条回复",
                    fmt_count(reply_count.max(0) as u64)
                ))
                .font_size(13.0),
            )
            .into()
    } else {
        StackPanel::new().into()
    };
    // 「回复」用 HyperlinkButton 而不是 Button：Button 有最小宽与内边距，在页脚这种
    // 次要位置里视觉重量过大——一个"回复"不该长得像主操作按钮。
    let reply_link: View = HyperlinkButton::new()
        .on_click({
            let uname = uname.clone();
            sender.callback(move |_| PlayerMsg::OpenReply((rpid, 0, uname.clone())))
        })
        .content(caption("回复").foreground(kit::text_secondary()))
        .into();

    // 长评论折叠：默认 4 行 +「查看更多」/「收起」（官方客户端的阈值）。折行宽度
    // 与 `comment_text_columns()` 同源，截断点数与真实显示行数才对得上。
    let is_expanded = state.expanded_comments.contains(&rpid);
    // **先剥表情转义串再折行/截断**：转义串是 5~8 个 ASCII 字符，在宽度计算里占
    // 实打实的列数，不剥的话「查看更多」的截断点会偏晚好几列；而且留着
    // `[doge]` 这种占位符文字、旁边再挂一张图，看起来就像没渲染成功的乱码。
    // 剥完正文为空（纯表情评论）时整段正文不出现，只留表情图带。
        // `Cow`：无表情评论（绝大多数）零分配，有表情时才构造新串。
    // `Cow`：无表情评论（绝大多数）零分配，有表情时才构造新串。
        // 直接借 `&c.message` 而非先 `c.message.clone()` —— 克隆一份正文只为
        // 随后被 `strip_emote_tokens` 以 `Cow::Borrowed` 借回同一个字符串，
        // 等于每条评论每次渲染白拷一遍正文（最长可达上千字符）。
        let message = strip_emote_tokens(&c.message, &c.emotes).unwrap_or_default();
        let message: &str = &message;
    let cols = comment_text_columns();
        let collapsed = truncate_display_lines(message, cols, COMMENT_COLLAPSED_LINES);
    // 「查看更多」只需要"是否被截断"这一个布尔（见下方 expander），而截断后的
    // 文本是要**move 进正文**的——旧写法 `short.clone()` 让每条被折叠的评论每次
    // 渲染多分配一份正文（最长上千字符），列表 300 条、稳态 ≥5 拍/s。
    let collapsed_is_some = collapsed.is_some();
    let body_text = if is_expanded {
            soft_wrap_column(message, cols)
    } else {
        match collapsed {
            Some(short) => short,
                None => soft_wrap_column(message, cols),
        }
    };
    // 正文块：纯表情评论（剥完为空）→ 整段跳过，不留一个 21px 的空行。
    let body_block: View = if message.is_empty() {
        StackPanel::new().into()
    } else {
        text_block(body_text)
            .font_size(COMMENT_BODY_FONT_SIZE)
            .line_height(COMMENT_BODY_LINE_HEIGHT)
            .text_wrapping(TextWrapping::Wrap)
            .is_text_selection_enabled(true)
            .foreground(kit::text_primary())
            .into()
    };
    // 表情图带 + 附图行。顺序按官方：正文 → 附图 → 表情（图是评论主体，表情是修饰）。
    // 两者都在正文之后、页脚之前——放页脚之后会被元信息栏挤到行的另一端去。
    let emote_strip = comment_emote_strip(&c.emotes);
    // 附图点击 → 全屏查看器。`OpenImage` 只带 URL（不带 CommentItem）：图片打开
    // 后评论列表可能被滚动/换页，带上整条评论只会让事件载荷大一圈而无用。
    let open_image = |url: &str| -> Callback<()> { sender.message(PlayerMsg::OpenImage(url.to_string())) };
    let picture_row = comment_picture_row(
        &c.pictures,
        // 正文列宽（DIP）：右栏 440 扣完外层 padding / 滚动条让位 / 卡片 padding /
        // 头像 / 列间距，与 `comment_text_columns()` 的推导同源。附图不许超它。
        // 用 ASCII 平均宽换算而不是 `COMMENT_BODY_WIDTH` 直接给：附图本来就是
        // 按"看着不超宽"的近似值定的，图片再宽一点才好看，硬贴 330 会显得挤。
        comment_text_columns() as f64 * comment_ascii_advance(),
        Some(&open_image),
    );
    // 评论里的外链 → 一个可点条目（用户反馈"链接希望点击跳转浏览器"，
    // 并进一步要求"**B 站视频链接要在 App 内直接跳播放**"）。
    //
    // **为什么不是行内超链**：正文是 `TextBlock`，WinUI 的行内链接要靠
    // `RichTextBlock` + `Hyperlink` inline，而 `Hyperlink` 的 uri 点击**没有**
    // 宿主回调（reactor 没暴露），要跳浏览器仍得自己接事件，代价是整条评论的
    // 渲染从 `TextBlock` 换成 `RichTextBlock`（字号/行高/选中的行为都不一样）。
    // 权衡后选"正文下方一个链接条目"：零渲染风险，且**绝大多数评论没有链接**，
    // 有链接的会多出一行可见入口 —— 比死文字强得多。
    //
    // **为什么不显示成蓝色**（用户提到"有的是蓝色、有的是灰色，很怪"）：颜色由
    // `HyperlinkButton` 模板决定，与"站内/外站"无关。现在按目标类型**显式**上色：
    // B 站视频用主色（= "在 App 内能看"），外站用次要色（= "要去浏览器"），
    // 两者一眼可分。
    //
    // 链接取自**剥表情后的正文**（表情已变成图，不该再参与链接识别）。
        let link_chip: View = match extract_url(message) {
        None => StackPanel::new().into(),
        Some(url) => {
            // 展示时截短：评论列窄，整条长 URL（带一堆查询串）会把按钮撑爆。
            // 截短只影响**显示**，打开的仍是完整 URL。
            let shown = if url.chars().count() > 48 {
                let head: String = url.chars().take(45).collect();
                format!("{head}…")
            } else {
                url.clone()
            };
            // B 站视频 → App 内播放；其他（含合集/番剧/外站/短链）→ 浏览器。
            let in_app = match parse_bilibili(&url) {
                Some(BilibiliTarget::Video { bvid, aid }) => {
                    Some(sender.message(PlayerMsg::OpenBilibiliVideo(bvid, aid)))
                }
                _ => None,
            };
            let color = if in_app.is_some() {
                kit::accent()
            } else {
                kit::text_secondary()
            };
            // ⚠️ 链序：`on_click` **消费** `HyperlinkButton` 返回 `View`，所以
            // `content` 必须在它**之后**调。
            let label = text_block(shown)
                .font_size(13.0)
                .foreground(color)
                .max_lines(1)
                .text_trimming(TextTrimming::CharacterEllipsis);
            let chip = HyperlinkButton::new();
            match in_app {
                Some(cb) => chip.on_click(cb).content(label).into(),
                None => chip
                    .on_click(sender.message(PlayerMsg::OpenUrl(url)))
                    .content(label)
                    .into(),
            }
        }
    };
    // 原文就放得下（`!collapsed_is_some`）→ 不给「查看更多」，避免出现点了没有
    // 新内容的空链接。
    let expander: View = if collapsed_is_some {
        HyperlinkButton::new()
            .on_click(sender.message(PlayerMsg::ToggleCommentExpanded(rpid)))
            .content(
                text_block(if is_expanded { "收起" } else { "查看更多" })
                    .font_size(13.0),
            )
            .into()
    } else {
        StackPanel::new().into()
    };

    // 头像列固定（Auto）+ 文本列星号（STAR 有界宽 → message text_block 的 wrap
    // 生效）。不能用 hstack：hstack 内 vstack 宽度=内容，text_block 无界宽不换行、
    // 长评论撑到屏幕外/被截断（用户反馈）。
    //
    // 外层套一个**只有内边距、没有背景也没有描边**的 `Border`。曾经给每条加
    // `card_bg` + 1px 描边 + 8px 圆角来划分区块，用户反馈"每条评论都套个框，视觉
    // 干扰、不清爽"——评论列表本身是连续内容流，外层已有一个大卡片，再套就是
    // "框中框"。区块感改由**排版**承担：列表 14px 间距（原来 10px）+ 字号字重
    // 分层（昵称 13px 次要色 / 正文 14px 主色 + 1.5 倍行高）+ 页脚整行次要色收尾。
    //
    // ⚠️ `View` 上没有 `with_key`（新版 key 走 KeyedView / keyed_children）；
    //    本函数返回 `View`，key 由调用方 `comment_section` 按 rpid 挂。
    Border::new()
        .padding(Thickness::uniform(12.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            Grid::new()
                .columns([GridLength::Auto, GridLength::Star(1.0)])
                .column_spacing(10.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((
                    avatar_view,
                    StackPanel::new()
                        // 行内间距 2 → 6。原来一条评论内部各行只隔 2px、评论之间
                        // 却只隔 10px，内外节奏倒挂，眼睛扫下来分不出"一条评论到
                        // 哪结束"——这是"密密麻麻"的直接成因。
                        .spacing(6.0)
                        // 文本列 Stretch：铺满 STAR 列有界宽 → 内部 footer grid 的
                        // STAR 才是"剩余有限宽"（否则无约束链一路向上，右侧操作被
                        // 推出列外）。
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .grid_column(1)
                        .children((
                            // 昵称行：昵称 + LV 药丸 + UP 药丸，官方是**同一行内联**，
                            // 不是独立行。药丸用稳定 key（"lv"/"up"）：等级与归属在
                            // 同一视频内不变，key 稳定才能让 reconciler 复用同一个
                            // native 控件，不每帧 remount。
                            StackPanel::new()
                                .orientation(Orientation::Horizontal)
                                .spacing(4.0)
                                .keyed_children(
                                    once(KeyedView::new(
                                        "uname",
                                        text_block(&uname)
                                            .font_size(13.0)
                                            .font_weight(FontWeight::SEMI_BOLD)
                                            .foreground(kit::text_secondary()),
                                    ))
                                        .chain(
                                            level_badge_view(c.level)
                                                .map(|v| KeyedView::new("lv", v)),
                                        )
                                        .chain(
                                            up_badge_view(c.mid != 0 && c.mid == up_mid)
                                                .map(|v| KeyedView::new("up", v)),
                                        ),
                                ),
                            // 正文：**14px = 全站正文标准**（`kit::body`）。原来这里
                            // 是 13px，和昵称 13px 撞在一起 → 正文没有比"谁发的"
                            // 更大，层级塌了，读起来是一片同质的小字。
                            //
                            // 行高 1.5×：WinUI 默认行高按字体度量算，14px 中文正文偏
                            // 挤，连续几行会"糊"在一起——这是"密密麻麻"里最后一块拼图。
                            //
                            // ⚠️ 排查闪退时曾把 `.line_height(21.0)` 摘掉（怀疑无界宽
                            // + 固定行高会让行内断行算出非法尺寸）。**二分已证明行高
                            // 无罪**：三次都在**没有行高**的情况下恢复正常，元凶是上面
                            // `like_button` 的 `resource_overrides`。故恢复。
                            // （正文/表情/附图三个块的构造已提到函数开头，见 `body_block`）
                            body_block,
                            // 评论里的外链（可点开系统浏览器）
                            link_chip,
                            // 图片评论（`content.pictures`）。等比缩放，绝不撑破列宽。
                            picture_row,
                            // 表情图带（`content.emote`）。正文里的转义串已在
                            // `strip_emote_tokens` 剥掉，这里只挂图。
                            emote_strip,
                            expander,
                            // 页脚：**元信息与操作合并成一行**（左=赞/时间/属地，
                            // 右=回复/共N条）。原来是上下两行 → 每条白占一行高度、
                            // 列表被拉长、扫读变慢。官方与 Pd 都是单行。
                            //
                            // Grid[STAR, Auto] 而不是 hstack：hstack 内各项按内容均分，
                            // 宽内容一多就把右侧操作挤出列外。窄窗口下先被压缩的
                            // 是左侧文字，操作区按内容宽始终完整。
                            Grid::new()
                                .columns([GridLength::Star(1.0), GridLength::Auto])
                                .column_spacing(8.0)
                                .horizontal_alignment(HorizontalAlignment::Stretch)
                                .children((
                                    StackPanel::new()
                                        .orientation(Orientation::Horizontal)
                                        .spacing(8.0)
                                        .vertical_alignment(VerticalAlignment::Center)
                                        .grid_column(0)
                                        .children((
                                            like_button,
                                            caption(fmt_comment_time(ctime))
                                                .foreground(kit::text_secondary()),
                                            // 拿不到属地就整段不出现（不留空标签）
                                            location.as_ref().map_or_else(|| View::from(StackPanel::new()), |v| {
                                                caption(v.clone())
                                                    .foreground(kit::text_secondary())
                                                    .into()
                                            }),
                                        )),
                                    StackPanel::new()
                                        .orientation(Orientation::Horizontal)
                                        .spacing(8.0)
                                        .vertical_alignment(VerticalAlignment::Center)
                                        .grid_column(1)
                                        .children((reply_link, thread_btn)),
                                )),
                            reply_box,
                        )),
                )),
        )
        .into()
}

/// 单条二级回复（楼中楼缩进展示；不嵌套）。带"回复"按钮 + 回复框。
fn comment_reply_item(
    &self,
    cx: &mut ViewContext<Self>,
    item: &CommentItem,
    data: &PlayerUiData,
) -> View {
    let _ = data;
    let r = item;
    let rpid = r.rpid;
    // 所属楼根 rpid：旧实现由 thread_view 以参数传入（root_rpid = 根评论 rpid），
    // 新版签名不带该参数 → 直接用 `CommentItem.root`（服务端返回的根 rpid，
    // 与 thread_view 的 root_rpid 同值）。
    let root = r.root;
    let uname = r.uname.clone();
    let avatar = r.avatar.clone();
    let message = r.message.clone();
    // ⚠️ 这里**不再取 `like_n`**：赞数与已赞态由 `comment_like_button` 内部按
    // rpid 查 `comment_like_overrides` 得出（两级共用同一份逻辑），本页脚不再
    // 维护第二份 —— 之前那份是"只能看不能点"的根源。
    let reply_is_open = self
        .reply_target
        .as_ref()
        .map(|(rt, p, _)| *rt == root && *p == rpid)
        .unwrap_or(false);
    let reply_box: View = if reply_is_open {
        // 同上：只在展开的那一条里取草稿（楼中楼列表同样整表重渲染）
        let text = self.reply_input.lock().unwrap().clone();
        reply_input_box(&cx.sender(), format!("回复 @{uname}"), text)
    } else {
        StackPanel::new().into()
    };
    // 属地：与主评论同款（剥前缀 → 判空 → 只写地名）。拿不到就整段不出现。
    let location = normalize_comment_location(&r.location).map(str::to_string);
    // 头像列固定（Auto）+ 文本列星号（STAR 有界宽 → message wrap 生效，同上）。
    // 正文选中可复制；soft_wrap 48 列与主评论一致（下钻视图全宽展示，
    // 不再缩进 36px——楼就是这里的主体列表）
    // ⚠️ 旧 `vstack(..).margin(left 4)` 的缩进用 `Border` 的 padding 表达
    //（StackPanel 也能设 margin，但这里外层已是 Border，直接给左内边距更直观）。
    Border::new()
        .padding(Thickness::new(4.0, 0.0, 0.0, 0.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            Grid::new()
                .columns([GridLength::Auto, GridLength::Star(1.0)])
                .column_spacing(6.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((
                    // 楼中楼回复头像 28px：`.decode_width(96)` 只解码 96px。
                    // 同样**可点进 UP 空间**（与主评论同款，匿名者不给回调——
                    // 接口没给 mid 时点开只会得到一个 mid=0 的空空间）。
                    {
                        let av: View = match Image::new().source(avatar) {
                            Ok(img) => img
                                .decode_width(96)
                                .stretch(Stretch::UniformToFill)
                                .width(28.0)
                                .height(28.0)
                                .into(),
                            Err(_) => StackPanel::new().into(),
                        };
                        if r.mid > 0 {
                            Button::new()
                                .style(ButtonStyle::Subtle)
                                .padding(Thickness::uniform(0.0))
                                .on_click({
                                    let mid = r.mid as i64;
                                    cx.callback(move |_| PlayerMsg::OpenCommenterUp(mid))
                                })
                                .content(
                                    Border::new()
                                        .corner_radius(CornerRadius::uniform(4.0))
                                        .content(av),
                                )
                                .into()
                        } else {
                            av
                        }
                    },
                    StackPanel::new()
                        .spacing(6.0)
                        .grid_column(1)
                        .children((
                            // 昵称行：昵称 + LV 药丸（与主评论同款）。**不判 UP 徽章**
                            // ——楼根才是本视频作者才有意义，子回复每条都挂 UP 药丸
                            // 会误导。
                            StackPanel::new()
                                .orientation(Orientation::Horizontal)
                                .spacing(4.0)
                                .keyed_children(
                                    once(KeyedView::new(
                                        "uname",
                                        text_block(&uname)
                                            .font_size(12.0)
                                            .font_weight(FontWeight::SEMI_BOLD)
                                            .foreground(kit::text_secondary()),
                                    ))
                                    .chain(
                                        level_badge_view(r.level).map(|v| KeyedView::new("lv", v)),
                                    ),
                                ),
                            // 表情（子回复也能发表情）：同样先剥转义串再折行，
                            // 剥完为空（纯表情回复）→ 正文整段不出现，只留图带。
                            // 附图只在一级评论有（接口不给子回复图片），故不渲染。
                            {
                                let text =
                                    strip_emote_tokens(&message, &r.emotes).unwrap_or_default();
                                let wrapped = if text.is_empty() {
                                    View::from(StackPanel::new())
                                } else {
                                    text_block(soft_wrap_column(&text, comment_text_columns()))
                                    .font_size(COMMENT_BODY_FONT_SIZE)
                                    .line_height(COMMENT_BODY_LINE_HEIGHT)
                                    .text_wrapping(TextWrapping::Wrap)
                                    .is_text_selection_enabled(true)
                                    .foreground(kit::text_primary())
                                    .into()
                                };
                                if text.is_empty() && r.emotes.is_empty() {
                                    // 理论上到不了（message 为空且无表情），但返回一个
                                    // 空 View 而不是 21px 空行，比让空 TextBlock 占位好。
                                    StackPanel::new().into()
                                } else {
                                    View::from(
                                        StackPanel::new()
                                            .spacing(4.0)
                                            .horizontal_alignment(HorizontalAlignment::Stretch)
                                            .children((wrapped, comment_emote_strip(&r.emotes))),
                                    )
                                }
                            },
                            // 页脚：单色 Like 图标 + 计数 + 时间 + 属地 + 回复。
                            //
                            // **为什么用 `SymbolIcon` 而不是 👍 emoji**：emoji 是
                            // **彩色位图字形**，在一块单色 UI 里格格不入（用户反馈
                            // "图标要白色的、不要乱七八糟颜色"）。`SymbolIcon` 是单色
                            // 字形、随 `foreground` 变色，天然融进主题。
                            StackPanel::new()
                                .orientation(Orientation::Horizontal)
                                .spacing(8.0)
                                .vertical_alignment(VerticalAlignment::Center)
                                .children((
                                    // 元组里各项类型必须统一（`children` 的 `IntoViews`
                                    // 按元组元素类型求同），所以每一项都显式转 `View`。
                                    //
                                    // ⚠️ **这一项必须和一级评论一样是可点的 toggle**
                                    // （用户反馈"二级评论只能看不能点，是个 bug"）。
                                    // 之前这里是"纯图标 + 纯文字"，看上去像按钮却点不动 ——
                                    // 比明确不可点更糟，用户只会当成坏了。逻辑直接复用
                                    // `comment_like_button`（同一份乐观更新 / 回滚 /
                                    // 连点去重），两边行为保证一致。
                                    View::from(PlayerWindow::comment_like_button(
                                        &CommentRowState {
                                            reply_target: self.reply_target.clone(),
                                            expanded_comments: self.expanded_comments.clone(),
                                            reply_input: std::sync::Arc::clone(&self.reply_input),
                                            comment_like_overrides: self
                                                .comment_like_overrides
                                                .clone(),
                                            comment_like_inflight: self
                                                .comment_like_inflight
                                                .clone(),
                                        },
                                        &cx.sender(),
                                        r,
                                    )),
                                    View::from(
                                        caption(fmt_comment_time(r.ctime))
                                            .foreground(kit::text_secondary()),
                                    ),
                                    // 拿不到属地就整段不出现
                                    location.map_or_else(|| StackPanel::new().into(), |v| {
                                        View::from(caption(v).foreground(kit::text_secondary()))
                                    }),
                                    View::from(
                                        HyperlinkButton::new()
                                            .on_click({
                                                let uname = uname.clone();
                                                cx.callback(move |_| {
                                                    PlayerMsg::OpenReply((
                                                        root,
                                                        rpid,
                                                        uname.clone(),
                                                    ))
                                                })
                                            })
                                            .content(
                                                caption("回复").foreground(kit::text_secondary()),
                                            ),
                                    ),
                                )),
                            // 回复输入框：点「回复」展开（`OpenReply` 置 reply_target），
                            // 发送/取消后收起。旧实现把它排在正文之后同一列。
                            reply_box,
                        )),
                )),
        )
        .into()
}

/// tab 切换按钮：当前选中项用 accent 高亮。
///
/// ⚠️ 旧 `.subtle()` 是"所有 tab 都是弱样式、选中再加 accent"——新库一个按钮
/// 只能有一种 `ButtonStyle` → 选中用 `Accent`、未选中用 `Subtle`（视觉等价）。
fn tab_button(&self, cx: &mut ViewContext<Self>, idx: u32, label: &str, active: bool) -> View {
    Button::new()
        .style(if active {
            ButtonStyle::Accent
        } else {
            ButtonStyle::Subtle
        })
        .on_click(cx.callback(move |_| PlayerMsg::SetActiveTab(idx)))
        .content(label.to_string()).into()
}
}

// ===================== 辅助自由函数 =====================

/// 评论正文上限（B 站接口硬限制 1000 字）。超了服务端直接拒，前端再拦一次是为了
/// 让用户**在发送前就看到**而不是提交完才发现白写。
const COMMENT_MAX_LEN: usize = 1000;

/// 正文长度是否可发送。空 / 超长都判 false。
///
/// 与 `send_comment` / `send_reply` 的守卫共用同一个判定，避免"按钮可点但点了
/// 没反应"（发送函数静默 return，界面却毫无反馈）。
fn comment_len_ok(text: &str) -> bool {
    let n = text.trim().chars().count();
    n > 0 && n <= COMMENT_MAX_LEN
}

/// 计数按**字符**而不是字节：B 站限制是"字数"，一个中文算 1；按字节算会显示
/// 3333/1000，用户以为只能写 333 个字。
fn comment_len_label(text: &str) -> String {
    let n = text.trim().chars().count();
    if n > COMMENT_MAX_LEN {
        format!("{n} 字 · 已超出 {COMMENT_MAX_LEN} 字")
    } else {
        format!("{n}/{COMMENT_MAX_LEN}")
    }
}

/// 评论 / 回复输入面板（"弹窗式"卡片）。
///
/// 用户反馈原输入框"太小、不舒服"：单行 `TextBox` 挤在评论行里，和旁边的「回复」
/// 文字链几乎齐平，既没地方看自己写了什么，也没法写长评。
///
/// 改成一张**带边框的浮层卡片**：多行输入区（96 DIP，够看三四行）+ 底部一行
/// 字数与操作。视觉上从"列表里一个输入框"变成"一张正在写的便条"，与用户"弹窗式"
/// 的预期一致；实现上仍是就地渲染的受控 `TextBox`，**不引入弹窗**——reactor 没有
/// `Popup` 元素（只有 `Flyout`，而 `Flyout` 既无 `IsOpen` 读数也无事件，无法在
/// "发送成功 / 取消"时由代码关闭，只能靠 light-dismiss，点了发送框就消失了，
/// 反而比就地展开更难用）。
///
/// `on_cancel` 为 `None` 时不渲染「取消」（顶部发评论没有"取消"概念——清空即可）。
/// 发送按钮在"空 / 超长 / 请求中"时禁用，替代了"点了没反应"。
fn composer_box(
    placeholder: String,
    value: String,
    on_type: Callback<Rc<str>>,
    on_send: Callback<()>,
    on_cancel: Option<Callback<()>>,
    send_text: String,
    send_enabled: bool,
) -> View {
    let len_text = comment_len_label(&value);
    let over = value.trim().chars().count() > COMMENT_MAX_LEN;
    Border::new()
        .background(kit::panel_bg())
        .border_brush(kit::card_border())
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(8.0)
        .padding(10.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            StackPanel::new()
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((
                    TextBox::new()
                        .text(value)
                        .placeholder_text(placeholder)
                        // 允许回车换行：写长评/分段时要能按 Enter（原来单行输入框按
                        // Enter 等于提交，用户想换行却发不出去）。
                        .accepts_return(true)
                        .text_wrapping(TextWrapping::Wrap)
                        .font_size(14.0)
                        .padding(Thickness::uniform(8.0))
                        .height(96.0)
                        .on_text_changed(on_type)
                        .horizontal_alignment(HorizontalAlignment::Stretch),
                    Grid::new()
                        .columns([GridLength::Star(1.0), GridLength::Auto])
                        .column_spacing(8.0)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .children((
                            View::from(caption(len_text).foreground(if over {
                                    kit::accent()
                                } else {
                                    kit::text_secondary()
                            })),
                            StackPanel::new()
                                .orientation(Orientation::Horizontal)
                                .spacing(8.0)
                                .grid_column(1)
                                .children((
                                    on_cancel.map_or_else(|| StackPanel::new().into(), |cb| {
                                        View::from(
                                            Button::new()
                                                .style(ButtonStyle::Subtle)
                                                .on_click(cb)
                                                .content("取消"),
                                        )
                                    }),
                                    View::from(
                                        Button::new()
                                            .is_enabled(send_enabled)
                                            .on_click(on_send)
                                            .content(send_text),
                                    ),
                                )),
                        )),
                )),
        )
        .into()
}

/// 楼中楼回复输入面板（`composer_box` 的回复形态：带「取消」）。
fn reply_input_box(sender: &LocalSender<PlayerMsg>, placeholder: String, value: String) -> View {
    let ok = comment_len_ok(&value);
    composer_box(
        placeholder,
        value,
        sender.callback(|s: Rc<str>| PlayerMsg::ReplyTyped(s.to_string())),
        sender.message(PlayerMsg::SendReply),
        Some(sender.message(PlayerMsg::CancelReply)),
        "发送".to_string(),
        ok,
    )
}

/// 给一个 `View` 施加 Grid 定位（行/列/跨行/跨列）。
///
/// 为什么需要它：`.grid_row(..)` / `.grid_column(..)` 来自 `GridChildExt`，
/// 而 `GridChildExt` 是 `LayoutControl` 的 blanket impl——**`View` 自己没有
/// 实现 `LayoutControl`**（只有 `Border` / `Grid` / `StackPanel` / `Button` 等
/// 具体控件有）。所以一旦某个子元素已经转成 `View`（例如 `player_area` 这类
/// 返回 `View` 的分区函数、或 `if/else` 分支产物），就无法再对它调定位方法。
/// 这里用一层**单格 Grid** 承载定位：Grid 默认不裁剪、不引入间距，子元素
/// 按 `Stretch` 填满该格，视觉上与直接定位等价。
fn positioned(
    content: View,
    row: i32,
    row_span: Option<i32>,
    column: Option<i32>,
    column_span: Option<i32>,
) -> View {
    let mut cell = Grid::new()
        .rows([GridLength::Star(1.0)])
        .columns([GridLength::Star(1.0)])
        .grid_row(row);
    if let Some(span) = row_span {
        cell = cell.grid_row_span(span);
    }
    if let Some(col) = column {
        cell = cell.grid_column(col);
    }
    if let Some(span) = column_span {
        cell = cell.grid_column_span(span);
    }
    cell.children((content,)).into()
}
//
// 说明（回执同步）：合并时请确认这些名字在 `src/window/player.rs` 里**没有**
// 重复定义（移入时实测该文件的自由函数区里 soft_wrap_column / sort_chip /
// fmt_comment_time / fmt_pubdate / civil_from_days / est_btn_w / err_summary
// 都**不存在**，所以本文件把它们一并移植进来）：
// - 本文件定义：`row_title` / `action_btn_label` / `soft_wrap_column` /
//   `sort_chip` / `fmt_comment_time` / `fmt_pubdate` / `civil_from_days` /
//   `est_btn_w` / `err_summary`。
// - 已存在、直接用：`fmt_count` / `fmt_duration` / `fmt_duration_ms`（model）、
//   `COMMENTS_CAP` / `desc_area_height()` / `info_area_h()` / `kit::panel_bg()` / `kit::card_bg()` /
//   `kit::text_primary()` / `kit::text_secondary()` / `kit::accent()`。
// - `diag_row` / `diagnostic_panel` 由他人负责（已在 `src/window/player.rs` 里），
//   本文件不定义、不调用。

/// 列表行标题：**单行省略号截断 + 悬停 Tooltip 显示全名**（移开即消失，
/// WinUI ToolTipService 原生行为）。
/// 超长视频名不再水平溢出（用户反馈合集/播放列表标题超出显示不全）。
/// **必须放在有界宽容器（grid STAR 列）内**——hstack 子元素宽度无界，
/// trimming 永不生效；调用处需用 grid 而非 hstack 排版行。
///
/// 旧实现返回 `TextBlock`（调用处还能继续链 `.bold()/.wrap()/.grid_column()`）；
/// 新版 `.tooltip()` 定义在 `TooltipExt: Into<View>` 上、**消费并返回 `View`**
/// → 只能一次把所有样式经参数传入并返回 `View`（调用处因此不能再对它链
/// TextBlock 方法）。调用处如需 grid 位置，请在调用后 `.grid_column(n)`。
fn row_title(
    text: &str,
    font_size: f64,
    color: Color,
    bold: bool,
    valign: Option<VerticalAlignment>,
    wrap: bool,
) -> View {
    let mut tb = text_block(text)
        .font_size(font_size)
        .max_lines(1)
        .text_trimming(TextTrimming::CharacterEllipsis)
        .foreground(color);
    if bold {
        tb = tb.font_weight(FontWeight::BOLD);
    }
    if let Some(v) = valign {
        tb = tb.vertical_alignment(v);
    }
    if wrap {
        tb = tb.text_wrapping(TextWrapping::Wrap);
    }
    // 新版 `.tooltip()` 返回 `AttachedView<TextBlock>`（`TooltipExt`），函数要返回
    // `View` → `.into()` 解回（`From<AttachedView<T>> for View`）。
    tb.tooltip(text).into()
}

/// 账号操作按钮文字：按请求状态 + 当前请求动作给出反馈。
/// 三个操作共享一个状态，用 `req` 里的动作类型区分当前在操作哪个。
/// 参考 PiliPlus ActionItem：成功**不**把按钮换成"完成"文字——保持图标+计数，
/// 高亮（accent）由 has_like/has_coin 状态驱动；只短暂显示"操作中…"。
/// 旧签名第 3 参是 `&MutationState<PlayAction>` → 新版 `&ReqState<PlayAction>`。
fn action_btn_label(
    action: PlayAction,
    req: &Option<(PlayAction, u32)>,
    state: &ReqState<PlayAction>,
    idle: String,
) -> String {
    let current = req.as_ref().map(|(a, _)| *a) == Some(action);
    match state {
        ReqState::Loading if current => "操作中…".to_string(),
        ReqState::Error(e) if current => err_summary(e),
        _ => idle,
    }
}

/// 操作栏按钮的内容：**单色 `SymbolIcon` + 文字**。
///
/// 为什么不用 emoji：👍⭐🔗📌 都是**彩色位图字形**，在一块单色 UI 里刺眼、且不受
/// 主题控制（用户反馈"图标要白色的、不要乱七八糟颜色"）。`SymbolIcon` 是单色字形、
/// 随所在控件的 `foreground` 自动变色 —— 已赞 / 已收藏时按钮是 Accent 样式，图标
/// 跟着变主色，不需要第二套彩色资源。
fn action_btn_content(symbol: Symbol, label: String) -> View {
    // ⚠️ 这里**不能**给 `SymbolIcon` 显式设前景：reactor �� `generated.rs` 只为直接
    // 声明该依赖属性的控件生成 setter，而 `SymbolIcon` 继承 `Control` 却没自己声明，
    // 所以它**没有** `foreground()` 方法（`TextBlock` 有）。唯一的替代是走
    // `SymbolIconForeground` 模板资源键，而模板资源键正是 2026-10-08 播放窗口崩溃的
    // 嫌疑区，不碰。图标前景统一由 `appearance.rs` 的 `WindowTheme` 总开关解决。
    action_btn_content_with_icon(SymbolIcon::new().symbol(symbol).into(), label)
}

/// 投币图标：**一个大写 `B`**。
///
/// 走这条路是被逼出来的，但结果是对的 —— 记录一下前面的两次失败与 PiliPlus 的
/// 依据，免得下次又去手搓图形：
///
/// - **不能用 `SymbolIcon`**：reactor 的 `Symbol` 枚举里没有投币。翻遍 100 多个
///   成员，最接近的 `Shop`（购物袋）/ `Favorite`（星）/ `Currency` 都不是这个意思。
/// - **不能用 `PathIcon` 画圆环**：它走 `GeometryFill` **填充**，画环要靠 nonzero
///   fill rule 挖洞，而填充规则在 reactor 侧没暴露 —— 方向猜错就是实心圆盘。
/// - **手搓描边（第一版）用户反馈"格格不入、发灰、太挤、猥琐"**：1.7 DIP 的细线
///   画在 18 DIP 画布上，视觉重量只有旁边实心字形的零头，挤在按钮里就是一根头发丝。
/// - **手搓实心盘 + 镂空（第二版）用户反馈"还是有点怪"**：形状对了但三个镂空笔画在
///   20 DIP 下糊成一团，读不出是"币"，而且和 B 站真实图标并不像。
/// - **PiliPlus 就是用一个大写 `B`**（用户提供的两张截图里，UP 名字右侧的投币按钮
///   与"稍后再看"时钟图标之间那个，正是粗体 `B` + 计数）。它是**字体字形**，
///   不是手绘路径 —— 字形天然清晰、跟随字号与主题，绝不会"糊"或"挤"。
///
/// 投币图标 = 一个 **20×20 DIP 的 `Canvas`** 里放一个大号 `B` 字体字形。
///
/// # 为什么是 Canvas，不是裸 TextBlock
///
/// 前面十几轮全在同一个死结里打转（15→20→18→16→15→20→22→18），根因是
/// `TextBlock` 的**框高和墨迹是同一个旋钮、同向**：
///
/// ```text
/// TextBlock  框高（排版行高）≈ 1.333 × 字号
/// TextBlock  墨迹（大写字高）  ≈ 0.704 × 字号
///            墨迹 / 框高        = 0.528   ← 固定值，改字号也改不动
/// SymbolIcon 框高（em 盒）     = 1.000 × FontSize
/// SymbolIcon 墨迹              ≈ 1.000 × FontSize   ← 图标正好填满 em 盒
///            墨迹 / 框高        = 1.000
/// ```
///
/// 实测（截图像素，DPI 144 → 缩放 1.5，脚本见下）印证了这两行：
///
/// | | 框高 | 图标墨迹 | 墨迹/框 |
/// |---|---|---|---|
/// | 点赞 👍 / 收藏 ⭐（参照） | 50px = **33.33 DIP** | 30px = **20.00 DIP** | 0.60（含 13.33 DIP 按钮内边距）|
/// | 分享 / 稍后再看 | 50px = 33.33 DIP | 18.0 / 19.3 DIP | 0.54 |
/// | 投币（裸 TextBlock，18px） | 56px = **37.33 DIP** | 19px = **12.67 DIP** | 0.34 |
///
/// 所以"框高等于邻居"**必然**推出"字号 = 20 / 1.333 = 15"，而那时墨迹只有
/// 15 × 0.704 = **10.6 DIP** —— 不到邻居 20.0 DIP 的一半。**这两件事用字体字形在
/// 数学上不可能同时满足。**
///
/// `Canvas` 解开它：WinUI 的 `Canvas` **不给子元素做布局压缩**（给的是无限可用
/// 空间，子元素按自身 desired size 摆在 (0,0)），且默认**不裁剪**。于是：
/// - `Canvas` 自身高度被 `.height(20)` 钉死 → 整排按钮的**框高**与邻居一致；
/// - 里面的 `TextBlock` 拿到无限空间 → 按 28px 完整绘制，**不被裁**；
/// - 墨迹 ≈ 28 × 0.704 = **19.7 DIP**，与邻居图标的 20.00 DIP 对齐。
///
/// # ⚠️ 两个旋钮现在真的独立了，但**别用错工具**
///
/// - 想调**框高** → 只改 `COIN_ICON_BOX_H`（Canvas 的 `.height`）。
/// - 想调**字形** → 只改 `COIN_ICON_FONT_SIZE`（`TextBlock` 的 `.font_size`）。
/// - **不要**把 `.height()` / `.line_height()` 加到 `TextBlock` 上：那是"给排版
///   行高设上限"，会把字**切掉**（用户 2026-09-29 实测"直接都被截住了"）。
///   `TextBlock` 在被压缩到小于自身行高时会裁剪 —— 这与"reactor 有没有暴露
///   `clip_to_bounds`"无关，别再拿"没暴露开关"当"不会被裁"的依据（那个错误结论
///   已经害了两轮）。
/// - **`.line_height()` 实测无效**：设 20 时框高仍按 `字号 × 1.333` 走，别指望它。
/// - `PathIcon` 也不行：reactor 声明了它，但**原生侧没有实现**（`native/winui`
///   里搜不到 `PathIcon` 的 set 分支），是死 API。
///
/// # 像素是怎么量的（别再靠观感猜）
///
/// `reactor` 只给 `Slider` 暴露了 `on_size_changed`（还只回调**宽度**），
/// Button 高度运行时读不到；`SymbolIcon` 只有 `new()`/`symbol()`，尺寸也读不出。
/// 所以用截图像素量：按钮有 1px 边框 → 边框就是框；框里最亮的像素就是墨迹。
/// 复现脚本见 `docs/research/` 旁的说明：抓屏前要先 `SetForegroundWindow`
/// （`ImageGrab` 抓的是屏幕当前内容，前面的窗口会遮挡），并按
/// `GetDpiForWindow / 96` 把**物理像素换算成 DIP**（本项目实测 DPI 144 → ×1.5）。
fn coin_icon(color: Color) -> View {
    Canvas::new()
        .width(COIN_ICON_BOX_H)
        .height(COIN_ICON_BOX_H)
        // 显式标注 `View`：元组元素同时满足 `From<TextBlock> for View` 与
        // `From<TextBlock> for Element`，让编译器自己挑会报 "type annotations
        // needed" 而不指出是哪一层缺标注。
        .children(({
            let t: View = text_block("B")
                .font_size(COIN_ICON_FONT_SIZE / font::scale())
                .font_weight(FontWeight::BOLD)
                .foreground(color)
                .margin(Thickness::new(0.0, COIN_ICON_TEXT_NUDGE, 0.0, 0.0))
                .into();
            t
        },))
        .into()
}

/// 投币按钮的**框高**（DIP）—— 与同排 👍/⭐/分享/稍后再看 的内容盒一致。
///
/// 实测（像素量，DPI 144）：改用 `Canvas` 之后，**五个按钮的顶边/底边完全落在
/// 同一行**（y=1174 / y=1225，高 51px = 34 DIP），框高问题解决。
const COIN_ICON_BOX_H: f64 = 20.0;

/// 投币 `B` **字形**的目标字号（DIP）。墨迹 ≈ `字号 × 0.704`，取 28 → 实测 27px
/// = 18.00 DIP，与邻居的 18.00~20.00 DIP 同一档（点赞 20.00 的 90%）。
///
/// ⚠️ 这是**目标**字号，`coin_icon` 会把它**除以全局缩放系数**再交给 reactor，
/// 于是渲染出来的实际字号恒等于本值。原因：这个 `B` 是个**图标**，不是正文 ——
/// 它旁边是 `SymbolIcon`（图钉/星标，不受字号缩放影响）。若让它跟着字号一起缩放，
/// 用户调大字号时 `B` 会单方面变大、从小图标变成大字母，配比就散了；而整排按钮
/// 的框高（`COIN_ICON_BOX_H`）也是定值，不会跟着长。
const COIN_ICON_FONT_SIZE: f64 = 28.0;

/// `B` 在 `Canvas` 里的**垂直微调**（DIP，负 = 上移）。
///
/// `Canvas` 不给子元素做对齐（子元素按自身 desired size 摆在 (0,0)），而文字在
/// 排版行盒里是**偏下**的（大写字高只占 1.333em 行盒的 0.704em，下方还留着降部
/// 与行距），所以必须手动提上去。
///
/// **这个值是量出来的，不是估的**（用户 2026-09-29 反馈"B 显示得有点偏下"）：
/// 逐像素量各按钮"图标墨迹中心 − 按钮框中心"——
///
/// ```text
/// 点赞 👍      −1.0 px      收藏 ⭐      −1.5 px
/// 分享         −0.5 px      稍后再看      −0.5 px
/// 投币 B       +9.5 px  ← 偏下 6.33 DIP
/// ```
///
/// 取邻居的共同值（约 −1 px）为目标，本值 = `-2.0(旧值) - 6.33 ≈ -8.3`。
/// 改 `COIN_ICON_FONT_SIZE` 之后**这个值要重量一次**：字号变了，行盒高度和
/// 文字在行盒里的位置都会变。
const COIN_ICON_TEXT_NUDGE: f64 = -8.3;

/// 画质描述 → **只留分辨率**的短名（用户 2026-09-29："1080P 就显示 1080P 就行了，
/// 不需要'高清'啊什么玩意"）。
///
/// B 站的 `accept_description` 自带画质形容词，照搬就会在按钮上显示成
/// "高清 1080P" / "4K 超清" / "1080P 更高画质"。这里从描述里挑出**第一个**形如
/// `360P`…`1080P` / `4K` / `8K` 的 token：
///
/// | 原描述 | 短名 |
/// |---|---|
/// | `高清 1080P`   | `1080P` |
/// | `4K 超清`       | `4K`   |
/// | `8K 超高清`     | `8K`   |
/// | `1080P 更高画质` | `1080P` |
/// | `流畅 360P`     | `360P` |
/// | `杜比视界`      | `杜比视界`（原样） |
/// | `HDR 真彩`      | `HDR 真彩`（原样） |
///
/// **没有分辨率 token 就原样返回**，不是返回空串：杜比视界 / HDR 真彩这类档位
/// 名字里根本没有"1080P"可摘，硬剥会把档位名剥没 —— 按钮上出现空白比多两个字
/// 糟糕得多。
///
/// 返回 `&str`：命中的 token 一定是原描述的某个连续片段（按空格切出来的），
/// 借它的生命周期即可，无需分配。
fn quality_short_name(desc: &str) -> &str {
    desc.split_whitespace()
        .find_map(resolution_token)
        .unwrap_or(desc)
}

/// 一个 token 是不是"分辨率"形态：`NNN P`（3~4 位数字 + 大写 P）或 `4K` / `8K`。
///
/// **容忍尾随的 `+`**：B 站的高码率档描述是 `1080P+ 高码率`，token 是 `1080P+`
/// 而不是 `1080P` —— 不剥这个 `+`，`1080P+` 整条判不成 token，按钮上就退回显示
/// 完整的"1080P+ 高码率"（单测 `quality_button_shows_resolution_only` 抓到的）。
/// 这里返回剥掉 `+` 后的切片，让调用方直接拿它当短名。
///
/// **只认大写 `P` / `K`**：B 站的描述里大小写是有意义的（`1080P` vs `1080p` 不会
/// 混用），放宽匹配只会引入误摘。
fn resolution_token(tok: &str) -> Option<&str> {
    // 穷举字节形态而不是"长度 + 末位判断"：后者要额外算 `tok.len()`、切 `&str`、
    // 还得防位数不足时索引越界，写出来比 match 长且更容易看错。
    let core = tok.strip_suffix('+').unwrap_or(tok);
    let ok = match core.as_bytes() {
        // `4K` / `8K`（超高分辨率只有一位数）
        [d, b'K'] => d.is_ascii_digit(),
        // `NNNP`（360P / 480P / 720P / 1080P）
        [a, b, c, b'P'] => a.is_ascii_digit() && b.is_ascii_digit() && c.is_ascii_digit(),
        // `NNNNP`（万一以后出现四位数）
        [a, b, c, d, b'P'] => {
            a.is_ascii_digit() && b.is_ascii_digit() && c.is_ascii_digit() && d.is_ascii_digit()
        }
        _ => false,
    };
    ok.then_some(core)
}

/// 合集内的相邻视频（上一集 / 下一集），按**合集顺序**取。
///
/// 返回 `(上一集 bvid, 下一集 bvid)`；任一为 `None` 表示"没有这一侧"——不在合集里、
/// 不在合集列表中（接口偶尔不含当前视频）、或已到头/到尾。
///
/// **为什么单独抽成纯函数**：控制条要判断"当前这一集是不是最后一个"来决定按钮是否
/// 置灰，而 `detail.collection` 的判据散在渲染里很容易写出 `i + 1` / `i - 1` 的
/// usize 下溢（第一集往回找会 panic 或绕回末尾）。`checked_sub` + `get` 把这三种
/// "没有"折叠成同一个 `None`，调用点不需要再判边界。
fn collection_neighbours(
    videos: &[CollectionVideoModel],
    cur_bvid: &str,
) -> (Option<String>, Option<String>) {
    let Some(idx) = videos.iter().position(|v| v.bvid == cur_bvid) else {
        return (None, None);
    };
    let prev = idx
        .checked_sub(1)
        .and_then(|i| videos.get(i))
        .map(|v| v.bvid.clone());
    let next = videos.get(idx + 1).map(|v| v.bvid.clone());
    (prev, next)
}

/// 操作栏按钮内容：**任意图标元素** + 文字。
///
/// `action_btn_content` 的推广版 —— 上一版签名写死 `Symbol`，于是"没有对应
/// `Symbol` 的图标"（投币）只能退化成纯文字。这里把图标放宽成 `View`，投币
/// 用 `coin_icon`（`Ellipse` + `Line` 拼的描边图元）走同一个出口。
fn action_btn_content_with_icon(icon: View, label: String) -> View {
    // ⚠️ 前景**必须显式给在这两个叶子元素上**，不能指望从 `Button` 继承。
    //
    // 原因：这一排按钮用 `ButtonStyle::Default` / `Accent`，而 WinUI 的按钮模板把
    // `ContentPresenter` 的 `Foreground` 硬绑到 `{ThemeResource ButtonForeground}`
    // ——那个资源的源头是 `ContentRoot.RequestedTheme`，我们从来没设过，于是它**只
    // 跟随系统**，无视应用内的浅/深设置（见 `appearance.rs` 里 `apply()` 的说明）。
    //
    // 症状：用户把主题设成浅色后，这一排在**白色区域**上仍是浅色字 —— 点赞数
    // "1.7万"、收藏数、分享数全部读不出来（用户截图标注）。
    //
    // 为什么在叶子元素上设就够：模板只会给 `ContentPresenter` 自己的 `Foreground`
    // 赋值，不会去改子 `TextBlock` / `SymbolIcon` 上已显式设好的 `Foreground`。
    // 所以这是唯一不碰任何模板资源键、且确定生效的位置。
    //
    // 同一批问题见 [`Self::tab_button`] 与 `window::app` 的侧栏导航（那两处的**文字**
    // 由模板生成，改不了，只能靠 `WindowTheme` 总开关）。
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(5.0)
        .vertical_alignment(VerticalAlignment::Center)
        .children((
            icon,
            caption(label).foreground(kit::text_primary()),
        ))
        .into()
}

/// 按**注释列实际剩余宽度**提前折行（用户要求：固定宽度内永不超过父容器）。
///
/// 右列 400 − 容器 padding 12×2 − 头像 32 − 列间距 6 − 滚动条 ~12 ≈ **326px**
/// 文本域。按视觉宽度（CJK=2、ASCII=1，13px 字 ≈ 6.5px/ASCII、13px/CJK，即
/// 每行 ≈ 50 ASCII ≈ 25 CJK）软换行——长 URL/英文串在行宽到达前被 `\n`
/// 强制折断，绝不溢出右缘（WinUI Wrap 对无空格长串不断行的漏洞用本函数
/// 评论者徽章（`LV5` / `UP`）。
///
/// 为什么不用现成的 `InfoBadge`：它只暴露 `value: i32`、不是 `ContentControl`，
/// 默认模板渲染的是数字点/数字胶囊，既给不出「LV5」这种带前缀的文本，也改不了
/// 模板（reactor 未开放 `ControlTemplate`）——套上去只会得到一个数字点，和官方
/// 的彩色药丸完全不像。所以这里用 `Border` + `TextBlock` 组合：这是 WinUI 表达
/// "小圆角标签"的标准做法，不算另造控件。
/// "小圆角标签"的通用实现。开放给 `window::article`（专栏评论区也画 LV 药丸）。
pub(crate) fn comment_badge(text: &str, background: Color, foreground: Color) -> View {
    Border::new()
        .background(background)
        .corner_radius(CornerRadius::uniform(3.0))
        .padding(Thickness::new(4.0, 1.0, 4.0, 1.0))
        .content(
            caption(text)
                .font_size(10.0)
                .font_weight(FontWeight::SEMI_BOLD)
                .foreground(foreground),
        )
        .into()
}

/// 把接口的 `reply_control.location` 归一成"纯属地值"，拿不到就返回 `None`。
///
/// 两个实测出来的事实（都是踩过的坑，别再简化掉）：
/// 1. **接口值自带前缀**：`"IP属地：湖北"`。直接拼 `"IP 属地：{value}"`
///    会渲染成「IP 属地：IP属地：湖北」——双重前缀。
/// 2. **拿不到属地时不是空串，而是只有前缀**：`"IP属地："`。只判 `is_empty()`
///    就会留下一个光秃秃的「IP 属地：」标签。
/// 所以顺序是：剥前缀 → trim → 判空。前缀变体（半角/全角冒号、有无空格）
/// 一次列全，与其在渲染处猜，不如在这里收敛成一个出口。
pub(crate) fn normalize_comment_location(raw: &str) -> Option<&str> {
    let mut rest = raw.trim();
    for prefix in ["IP属地：", "IP属地:", "IP 属地：", "IP 属地:"] {
        if let Some(stripped) = rest.strip_prefix(prefix) {
            rest = stripped;
            break;
        }
    }
    let rest = rest.trim();
    (!rest.is_empty()).then_some(rest)
}

/// LV 徽章配色：按 B 站等级区间取色（0~3 灰、4~5 蓝、6 粉、>6 橙），
/// 与官方观感一致。等级未知（0）时返回 `None` 由调用方跳过。
pub(crate) fn level_badge_view(level: i64) -> Option<View> {
    if level <= 0 {
        return None;
    }
    const WHITE: Color = Color::argb(0xFF, 0xFF, 0xFF, 0xFF);
    let background = match level {
        0..=3 => Color::argb(0xFF, 0x88, 0x92, 0x9E),
        4..=5 => Color::argb(0xFF, 0x7A, 0xB4, 0xF3),
        6 => Color::argb(0xFF, 0xF1, 0x78, 0xC8),
        _ => Color::argb(0xFF, 0xFF, 0xA5, 0x2E),
    };
    Some(comment_badge(&format!("LV{level}"), background, WHITE))
}

/// UP 徽章（评论者是本视频 UP 主）。用 `mid` 与 `detail.up_mid` 比对判定。
fn up_badge_view(is_up: bool) -> Option<View> {
    if !is_up {
        return None;
    }
    Some(comment_badge(
        "UP",
        Color::argb(0xFF, 0xFF, 0x7A, 0x85),
        Color::argb(0xFF, 0xFF, 0xFF, 0xFF),
    ))
}

/// 直接从源头消除）。尊重原始换行（如 B 站评论自带的段落）。
/// 按 **48 列**折行，留滚动条内侧余量。
pub(crate) fn soft_wrap_column(text: &str, col_width: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut w = 0usize;
    for ch in text.chars() {
        if ch == '\n' {
            out.push('\n');
            w = 0;
            continue;
        }
        let cw = if ch as u32 >= 0x2E80 { 2usize } else { 1usize };
        if w + cw > col_width {
            out.push('\n');
            w = 0;
        }
        out.push(ch);
        w += cw;
    }
    out
}

/// 判断软折行后是否**能装进** `max_lines` 行 —— [`truncate_display_lines`] 的
/// 零分配预检，也是"要不要显示「查看更多」"的判据。
///
/// 必须与 `truncate_display_lines` 的主循环**逐字同判**（换行计行、宽字符按
/// 2 列、超列即换行、纯尾随换行不算截断）。这里只做算术、不产出字符，因此
/// 不需要 `String`；主循环保持原样（它要顺便产出截断后的文本）。
fn fits_within(text: &str, col_width: usize, max_lines: usize) -> bool {
    let mut width = 0usize;
    let mut line = 0usize;
    let mut iter = text.chars().peekable();
    while let Some(ch) = iter.next() {
        if ch == '\n' {
            line += 1;
            width = 0;
            if line >= max_lines {
                // 与主循环同款：跳过连续换行后还有内容才算"放不下"。
                while matches!(iter.peek(), Some('\n')) {
                    iter.next();
                }
                return iter.peek().is_none();
            }
            continue;
        }
        let char_width = if ch as u32 >= 0x2E80 { 2usize } else { 1usize };
        if width + char_width > col_width {
            line += 1;
            width = 0;
            if line >= max_lines {
                return false;
            }
        }
        width += char_width;
    }
    true
}

/// 把正文按 `col_width` 软折行后，截到 `max_lines` 个显示行；超出则末尾加省略号。
///
/// 返回 `None` 表示**原文本来就放得下**，调用方据此决定要不要给「查看更多」。
/// 宽度口径必须和 [`soft_wrap_column`] 一致（CJK 记 2 列、其余记 1 列），否则
/// "截断行数"和"实际显示行数"对不上，会出现点了展开也没有新内容。
fn truncate_display_lines(text: &str, col_width: usize, max_lines: usize) -> Option<String> {
    let col_width = col_width.max(1);
    let max_lines = max_lines.max(1);
    // **先做一次零分配的"装得下吗"预检**：绝大多数评论在 4 行内就放得下，而下面
    // 那个 `String::with_capacity(text.len())` 会在主循环**之前**分配整条正文的
    // 副本、然后在 `if !truncated { return None }` 处整个丢掉。评论列表每次渲染
    // 对全部（最多 `COMMENTS_CAP = 300`）条各跑一次，等于数百次"完整拷贝正文随后
    // 即扔"；播放中每秒至少 5 拍。
    //
    // 判据与主循环**逐字相同**（换行计行、宽字符按 2 列、超列即换行、纯尾随换行
    // 不算截断），否则会把"其实需要截断"的判成不需要 —— 那是可见的 UI 回归
    // （长评论不再折叠）。下面的 `fits_within` 就是这个判据的唯一实现，两处共用。
    if fits_within(text, col_width, max_lines) {
        return None;
    }
    let mut chars = text.chars().peekable();
    let mut out = String::with_capacity(text.len());
    let mut width = 0usize;
    let mut line = 0usize;
    let mut truncated = false;
    while let Some(ch) = chars.next() {
        if ch == '\n' {
            line += 1;
            width = 0;
            if line >= max_lines {
                // 后面还有正文才算需要截断；纯尾随换行不算。
                while matches!(chars.peek(), Some('\n')) {
                    chars.next();
                }
                truncated = chars.peek().is_some();
                break;
            }
            out.push('\n');
            continue;
        }
        let char_width = if ch as u32 >= 0x2E80 { 2usize } else { 1usize };
        if width + char_width > col_width {
            line += 1;
            width = 0;
            if line >= max_lines {
                truncated = true;
                break;
            }
            out.push('\n');
        }
        out.push(ch);
        width += char_width;
    }
    if !truncated {
        return None;
    }
    // 省略号本身占 1 列，**必须在最后一行腾出位置**，不能直接追加。
    //
    // 直接追加的后果：最后一行变成「满 N 列 + 省略号」= 实际 N+1 列，超出正文列
    // 宽一个字形 → WinUI 的 Wrap 会在那个字形处再折一次，出现一行只剩一个字的
    // "孤字行"，而且预折行与真实折行从此对不上（`comment_text_columns()` 那条契约
    // 要防的正是这个）。
    //
    // 腾位方式：从末尾往前删，**优先删窄字形**，所以删 1 个 ASCII 优先于删 1 个
    // 中文（删中文会让末行少一个字，观感上更突兀）。极端情况（末行全是宽字形、
    // `col_width` 又是奇数）删一个 2 列字形会少 2 列 —— 那就让末行短一点，也比
    // 溢出强。
    const ELLIPSIS_W: usize = 1;
    while out
        .rfind('\n')
        .map(|nl| display_width(&out[nl + 1..]) + ELLIPSIS_W > col_width)
        .unwrap_or(display_width(&out) + ELLIPSIS_W > col_width)
    {
        // 找到最后一行里最靠后的一个**窄**字形删掉；没有窄的（全是中文）就删最后一个。
        let tail_start = out.rfind('\n').map(|i| i + 1).unwrap_or(0);
        let tail = &out[tail_start..];
        let victim = tail
            .char_indices()
            .rev()
            .find(|(_, c)| (*c as u32) < 0x2E80)
            .map(|(i, _)| tail_start + i)
            // 全是宽字形：删最后一个字符。用 `last_char_start` 而不是
            // `out.len() - tail.chars().count()` —— 后者算出的是"倒数 N 个字节"，
            // 对中文会落在字符中间。
            .unwrap_or_else(|| tail_start + last_char_start(tail));
        out.remove(victim);
    }
    out.push('…');
    Some(out)
}

/// 找 `s` 里**最后一个字符**的字节下标。
///
/// 为什么不能用 `s.len() - 1`：那是倒数**一个字节**，对含多字节字符的字符串会落在
/// 字符中间，后续 `remove(..)` / `&s[..i]` 直接 panic（`char boundary`）。这个坑是
/// "行数变化时"才撞上的 —— 之前 `truncate_display_lines` 的测试用固定 24 个中文字，
/// 截断点总是落在 3 的倍数上；改成按列数推导之后截断点随字号变，才暴露出有一条
/// 分支会落到非字符边界。
///
/// `char_indices().next_back()` 返回 `(最后字符的起始下标, 该字符)`，正是要的。
fn last_char_start(s: &str) -> usize {
    s.char_indices().next_back().map(|(i, _)| i).unwrap_or(0)
}

/// 视觉宽度（CJK / 全角记 2 列，其余记 1 列）。与 [`soft_wrap_column`] 同一口径。
fn display_width(s: &str) -> usize {
    s.chars()
        .map(|c| if c as u32 >= 0x2E80 { 2 } else { 1 })
        .sum()
}

/// 评论正文的**声明**字号（DP）。
///
/// 折行推导、附图宽度、正文行高都从这一个值派生的：任何"按字号手算尺寸"的地方
/// 都必须引用这些常量，而不是各自写 `14.0` / `21.0` —— 那样字号一改就会漏掉
/// 某一处，症状是"某一块的排版和正文对不上"（最典型的就是孤字行复发）。
const COMMENT_BODY_FONT_SIZE: f64 = 14.0;

/// 评论正文的**声明**行高（DP），= 字号 × 1.5。
const COMMENT_BODY_LINE_HEIGHT: f64 = 21.0;

/// 全角（CJK）字符在 14px 下的真实前进宽度（DIP）。
///
/// Segoe UI / 微软雅黑这类界面字体中 CJK 是**正好 1 em**，所以 14px 字 = 14.0 DIP。
///
/// ⚠️ **这条是 2026-10-04 那次修复的关键**：原来的列宽推导按「1 列 = 6.9 DIP」
/// （**ASCII** 的平均宽）换算，而模型里 CJK 记 **2 列** = 13.8 DIP。看起来只差
/// 0.2 DIP，但它是**乘以整行字数**的 —— 一行 24 个全角字按模型算 331 DIP、
/// 按真实字形算 **336 DIP**，而正文可用宽只有 330。于是预折行放下的每一行真实
/// 都装不下，WinUI 的 Wrap 必然**再折一次**，把行尾那个字甩成孤零零的一行
/// （用户 2026-10-04 截图："为什么每次在第二行只出来一个字"，几乎每条评论都有）。
///
/// 换句话说：拿 ASCII 的宽度去标定一个**以 CJK 为主**的栏，每行都会多算半个字。
const COMMENT_CJK_ADVANCE_AT_14: f64 = 14.0;

/// ASCII 平均前进宽度在 14px 下的标定值（DP）。
///
/// **只用于附图最大宽度**（按"图不超过正文列"取一个近似值），不参与折行推导 ——
/// 折行必须按占绝大多数行宽的全角字算，理由见 [`COMMENT_CJK_ADVANCE_AT_14`]。
const COMMENT_ASCII_ADVANCE_AT_14: f64 = 6.9;

/// 评论正文列的可用宽（DIP）：右栏 440 逐层扣完 padding / 滚动条让位 / 卡片 /
/// 头像 / 列间距 —— 440 − 24(外层 padding) − 16(滚动条让位) − 24(卡片 padding)
/// − 36(头像) − 10(列间距) = 330。
///
/// **⚠️ 这是一个纯 DIP 的定值，不随字号缩放** —— 栏宽来自布局（列宽 + padding），
/// 不含字号。所以字号一调，每行能放几个字就得重新算（见 [`comment_text_columns`]）。
const COMMENT_BODY_WIDTH: f64 = 330.0;

/// 全角字宽的**护栏比例**：预折行必须比可用宽**窄至少**这么多。
///
/// 为什么必须留护栏，而不是"能放几个就放几个"：`floor(可用宽 / 字宽)` 让行宽**天然
/// 逼近**可用宽 —— 实测无护栏时，全缩放区间的最小余量是 **0.0047 DIP**（≈ 1/145
/// 像素，精确到不是 0，但同样毫无意义）。而 WinUI 在"行宽与可用宽只差千分之几 DIP"
/// 时会不会提前折一个字，取决于字形 advance 的亚像素舍入 —— 那是**没法从代码判定、
/// 只能实测**的行为。留 0.0047 DIP 等于把成败押在舍入方向上；留 ≥ 0.1 DIP 则两种
/// 舍入方向都安全。
///
/// 更隐蔽的是**它只在某些字号上出现**：默认字号（14px）下余量恰好 8 DIP，看着完全
/// 正常，所以"现在没事"完全掩盖了地雷 —— 等用户一动字号滑块撞上，症状是"偶发两行
/// 里掉一个字"，与"WinUI 的折行有 bug"无法区分。这正是 2026-10-04 那个孤字行 bug
/// 的同款陷阱，只是换了个触发条件。
///
/// 1% 是代价与安全的平衡：默认字号下 `floor((330 − 0.14) / 14) = 23`，
/// **46 列不变**（钉死那个值的测试不会红）；而全区间最小余量从 0.0047 抬到
/// **0.1193 DIP**（25 倍），且不至于少排一个字。
const COMMENT_WRAP_GUARD_RATIO: f64 = 0.01;

/// 当前字号下全角字符的真实前进宽度（DIP）。
///
/// = 声明字号 × 全局字号缩放（`prefs::font`），也就是 reactor 下发给原生控件的
/// **实际**渲染字号。**不要**用 `COMMENT_CJK_ADVANCE_AT_14` 直接算 —— 那等于假设
/// 用户没调过字号，而用户调了就会重演孤字行。
fn comment_cjk_advance() -> f64 {
    effective(COMMENT_CJK_ADVANCE_AT_14)
}

/// 当前字号下 ASCII 平均前进宽度（DIP），附图最大宽用它推。
fn comment_ascii_advance() -> f64 {
    effective(COMMENT_ASCII_ADVANCE_AT_14)
}

/// 评论正文列的折行宽度（列）。**截断与折行必须共用同一个值**，否则"显示 4 行"
/// 和"实际占几行"对不上，点了「查看更多」也没有新内容。
///
/// 推导 = `floor((正文可用宽 − 护栏) / 当前全角字宽) × 2`（CJK 记 2 列）。
/// 默认字号下就是 `floor((330 − 0.14) / 14.0) = 23` 个全角字 → **46 列**。
///
/// 这样预折出来的满行真实宽 23 × 14 = **322 DIP ≤ 330**（留 8 DIP 余量），WinUI
/// 不会再折一次 → 不再出现孤字行。而 24 个字需要 336 DIP > 330，本来就放不下，
/// 所以 23 是**能排下的最大值**，不是保守取值。
///
/// 护栏见 [`COMMENT_WRAP_GUARD_RATIO`]：它保证行宽与可用宽之间**始终**留得下
/// 亚像素余量，而不是在某些字号下恰好相等。
///
/// **为什么是函数而不是常量**：全局字号可调（`prefs::font`），而正文列宽是固定
/// DIP —— 两者一变，行内字数就必须跟着变。写成常量的话，用户把字号调大就会重演
/// 2026-10-04 那个孤字行 bug，而且只在"大字号"下出现，最难自查。
///
/// ⚠️ 已知边界：这套推导假定所选字体的 CJK 前进宽**正好 1 em**（雅黑/思源/等线等
/// 主流中文字体都如此）。挑了个 CJK 字宽不是 1 em 的字体（如某些书法体），真实
/// 前进宽会与推算值有偏差，可能再次出现行尾孤字。要根治得向 DirectWrite 实测
/// glyph advance，代价是一套 COM 调用；目前判断收益不抵复杂度，故留在此记档。
fn comment_text_columns() -> usize {
    let advance = comment_cjk_advance();
    let usable = COMMENT_BODY_WIDTH - advance * COMMENT_WRAP_GUARD_RATIO;
    let per_line = (usable / advance).floor();
    // 下界 8 列（4 个全角字）：字号被夹在 0.75~1.60，正常算出来不会低于 32；
    // 这个下界只为防"字号除以 0 / 非有限"这类坏值把 `soft_wrap_column` 变成死循环。
    let per_line = if per_line.is_finite() && per_line >= 8.0 {
        per_line
    } else {
        8.0
    };
    (per_line as usize) * 2
}

/// 折叠时保留的显示行数（官方客户端的「查看更多」阈值）。
const COMMENT_COLLAPSED_LINES: usize = 4;

/// 一条评论里最多渲染几个表情。
///
/// 上限的理由不是"省性能"，而是**排版**：表情走横向 `StackPanel`，不会被折行，
/// 一条塞了 30 个表情的评论会把整行列撑出评论列、把页脚推出可视区。官方客户端
/// 也是一行排不下就只显示前几个。
const MAX_COMMENT_EMOTES: usize = 6;

/// 一条评论里最多渲染几张附图（同上：不折行，超了会横着溢出）。
const MAX_COMMENT_PICTURES: usize = 3;

/// 进度条 hover 的指针节流窗口（ms）。见 `slider_hover_layer` 处的注释：
/// 指针事件数百 Hz，而每条消息都触发整窗重建；60ms 让气泡跟随仍然跟手
/// （远快过一帧），把重渲染压到 ≤17 次/s。
const SLIDER_HOVER_PING_THROTTLE_MS: u64 = 60;

/// 附图显示尺寸上限（DIP 的长边）。评论列正文宽 330，附图比正文大一号才看得清，
/// 但也不能吃满整列——否则一条带图评论就是一屏。
const COMMENT_PICTURE_MAX: f64 = 132.0;

/// 表情图显示边长（DIP）。官方评论表情约 22px。
const COMMENT_EMOTE_SIZE: f64 = 24.0;

/// 从正文里删掉表情转义串。
///
/// 官方把表情**内联**在正文里（正文出现 `[doge]`，旁边挂图）。reactor 的
/// [`windows_reactor::RichTextInline`] 只有 `Run` / `Hyperlink` / `LineBreak`，
/// **没有 InlineUIElement**，行内插不进控件——所以改成"正文剥掉转义串 + 下方
/// 一条表情图带"的降级形态。
///
/// 剥的是**字符串**而不是渲染时隐藏：留在正文里会让用户同时看到 `[doge]` 和那张图，
/// 像是没渲染成功的乱码。
///
/// 顺序有意义：必须**先剥再算折行**。转义串是 5~8 个 ASCII 字符，在宽度计算里
/// 会占掉实打实的列数，不剥的话「查看更多」的截断点会偏晚好几列。
/// 表情只有图片没有文字（不剥）时返回 `None`，让调用方整段跳过正文。
pub(crate) fn strip_emote_tokens<'a>(
    message: &'a str,
    emotes: &[CommentEmote],
) -> Option<Cow<'a, str>> {
    // **绝大多数评论没有表情**（无表情的比例远高于有条目的）。这条早退原本
    // 仍然整条 `to_string()`——评论列表每次渲染对全部 300 条各拷一份正文，
    // 纯属浪费。返回借用的 `Cow::Borrowed`：调用方全都只读（折行 / 截断 /
    // `text_block`），零分配即可用；有表情的少数情况才真的构造新串。
    if emotes.is_empty() {
        return Some(Cow::Borrowed(message));
    }
    // 长的 token 先删：两个 token 互为前缀时（`[a]` / `[ab]`）先删短的会在长
    // token 里留下半个 `[`，渲染成乱码。
    let mut tokens: Vec<&str> = emotes
        .iter()
        .map(|e| e.token.as_str())
        .filter(|t| !t.is_empty())
        .collect();
    tokens.sort_unstable_by_key(|t| Reverse(t.chars().count()));
    let mut out = message.to_string();
    for token in tokens {
        if out.contains(token) {
            out = out.replace(token, "");
        }
    }
    // 剥完只可能是空串（原文只有表情）或非空正文；trim 掉表情前后留下的多余空格。
    let trimmed = out.trim();
    (!trimmed.is_empty()).then(|| Cow::Owned(trimmed.to_string()))
}

/// 表情图带（一行单色小图）。`emotes` 为空时返回 `StackPanel::new().into()`，调用方不必判。
///
/// 不给点击：表情没有可打开的独立页面（`jump_title` 只是个名字），点它没有官方
/// 对应行为，做个"点了弹个 tooltip"的假交互比不做更糟。
pub(crate) fn comment_emote_strip(emotes: &[CommentEmote]) -> View {
    if emotes.is_empty() {
        return StackPanel::new().into();
    }
    let shown = emotes.len().min(MAX_COMMENT_EMOTES);
    let children: Vec<View> = emotes
        .iter()
        .take(shown)
        .map(|e| {
            View::from(
                Image::new()
                    .source(display_uri(&e.url))
                    .map(|img| {
                        img.decode_width(64)
                            .stretch(Stretch::Uniform)
                            .width(COMMENT_EMOTE_SIZE)
                            .height(COMMENT_EMOTE_SIZE)
                    })
                    .unwrap_or_else(|_| Image::new())
                    .automation_name(e.title.clone()),
            )
        })
        .collect();
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(4.0)
        .horizontal_alignment(HorizontalAlignment::Left)
        .keyed_children(
            children
                .into_iter()
                .enumerate()
                .map(|(i, v)| KeyedView::new(format!("emote-{i}"), v)),
        )
        .into()
}

/// 附图行（图片评论）。
///
/// **按原始宽高等比缩放**：接口给的是原图尺寸（实测常见 2000×1500、甚至竖图），
/// 直接按固定方框 `Stretch::UniformToFill` 会把竖图裁成横条、或把图撑出评论列。
/// 宽高缺失（接口未给）时退化成方图——宁可方一点，也不要比例失真。
///
/// `max_w` = 评论正文列宽（由 `comment_text_columns()` 与当前字号算出），保证图
/// 不会溢出。附图行（图片评论）。
///
/// `on_open` 收**每张图自己的**打开回调（而不是一个共用回调）—— 一条评论可以
/// 带 3 张图，点第二张不该打开第一张。`None` 的图不给点击区。
pub(crate) fn comment_picture_row(
    pictures: &[CommentPicture],
    max_w: f64,
    on_open: Option<&dyn Fn(&str) -> Callback<()>>,
) -> View {
    if pictures.is_empty() {
        return StackPanel::new().into();
    }
    let shown = pictures.len().min(MAX_COMMENT_PICTURES);
    let children: Vec<View> = pictures
        .iter()
        .take(shown)
        .map(|p| {
            // 等比缩放到长边 ≤ COMMENT_PICTURE_MAX、且不超正文列宽。
            // 至少给 32 DIP 的下限：极端细长图（20000×1）按长边缩会得到 0.007 DIP
            // 的"看不见"，那等于把用户的图吞了。
            let (w, h) = if p.width > 0 && p.height > 0 {
                let scale = (COMMENT_PICTURE_MAX / p.width.max(p.height) as f64)
                    .min(max_w / p.width as f64);
                (
                    (p.width as f64 * scale).max(32.0),
                    (p.height as f64 * scale).max(32.0),
                )
            } else {
                (COMMENT_PICTURE_MAX, COMMENT_PICTURE_MAX)
            };
            let img = Image::new()
                .source(display_uri(&p.url))
                // 缩略图阶段只按显示尺寸解码；放大时走**另一条** Image（原图 URL
                // + 不限解码宽），不在这里预取原图 —— 缩略图够用就行。
                .map(|img| img.decode_width(280).stretch(Stretch::Uniform))
                .unwrap_or_else(|_| Image::new())
                .width(w)
                .height(h);
            // ⚠️ 链序：`content` 消费 Border，`on_tapped` 也在 `Into<View>` 扩展上，
            // 所以先 `on_tapped` 再 `content`（反过来会对 `View` 调 `content`）。
            //
            // 点击放大（用户反馈"评论图片点不动，也没法保存/放大看"）：必须有
            // `Button` 才拿得到点击区（`Image` / `Border` 都不是 `ButtonBase`）。
            //
            // ⚠️ **用 `on_click` 而不是 `on_tapped`**：`on_tapped` 是 reactor 的
            // **Tapped 路由事件**（按下与抬起在同一元素内才算），它需要宿主
            // **显式订阅**才派发；而 `Button` 自己的 `Click` 事件是控件内建的。
            // 第一版挂在 Button 上用了 `on_tapped` —— 结果**点了完全没反应**
            //（用户截图确认）。`Subtle` 样式去掉按钮自身的底色与边框，让它在
            // 视觉上仍然只是那张图。
            match on_open.map(|f| f(&p.url)) {
                Some(cb) => {
                    // ⚠️ 链序：`on_click` **消费** `Button` 并返回 `View`，所以
                    // `content` 只能在它**之后**调（反过来就是对 `View` 调
                    // `content`，编译报 "no method named `content` on `View`"）。
                    let b = Button::new()
                        .style(ButtonStyle::Subtle)
                        .padding(Thickness::uniform(0.0))
                        .on_click(cb);
                    View::from(b.content(Border::new().corner_radius(4.0).content(img)))
                }
                None => View::from(Border::new().corner_radius(4.0).content(img)),
            }
        })
        .collect();
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Left)
        .keyed_children(
            children
                .into_iter()
                .enumerate()
                .map(|(i, v)| KeyedView::new(format!("pic-{i}"), v)),
        )
        .into()
}

/// 评论排序切换 chip：选中高亮，点击回调 idx。
/// 点击走 `on_tapped`（Tapped 路由事件：按下与抬起在同一元素内才算点击）；
/// 回调经 `cx.message(..)` 排队 `PlayerMsg::CommentSort(idx)`（事件回调不改状态）。
fn sort_chip(cx: &mut ViewContext<PlayerWindow>, label: &str, selected: bool, idx: u32) -> View {
    Border::new()
        .background(if selected {
            kit::accent()
        } else {
            Color {
                a: 40,
                r: 0xFB,
                g: 0x72,
                b: 0x99,
            }
        })
        .corner_radius(5.0)
        .padding(Thickness::uniform(6.0))
        .on_tapped(cx.message(PlayerMsg::CommentSort(idx)))
        .content(
            text_block(label)
                .font_size(12.0)
                .foreground(if selected {
                    Color {
                        a: 255,
                        r: 0xFF,
                        g: 0xFF,
                        b: 0xFF,
                    }
                } else {
                    kit::text_secondary()
        })).into()
}

/// 评论时间：<7 天显示相对时间，否则 "MM-DD"。
pub(crate) fn fmt_comment_time(ctime: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let diff = now.saturating_sub(ctime).max(0);
    if diff < 60 {
        "刚刚".to_string()
    } else if diff < 3600 {
        format!("{}分钟前", diff / 60)
    } else if diff < 86400 {
        format!("{}小时前", diff / 3600)
    } else if diff < 86400 * 7 {
        format!("{}天前", diff / 86400)
    } else {
        let (_, m, d) = civil_from_days(ctime.div_euclid(86400));
        format!("{m:02}-{d:02}")
    }
}

/// 发布时间 → "yyyy-MM-dd HH:mm:ss"（本地时区精确时刻，用户要求不要相对时间）。
/// jiff 处理 unix 秒 → 系统时区转换（Windows 时区正确，不写死 UTC 偏移）。
///
/// **调用方必须走 [`PlayerWindow::pubdate_text`]** —— 本函数每次调用都要
/// `TimeZone::system()` + 一次时区换算，而它对同一支视频是**常量**，
/// 详情区每帧都会重算一遍。`pubdate_text` 按 `pubdate` 值记忆化。
fn fmt_pubdate(secs: i64) -> String {
    match Timestamp::from_second(secs) {
        Ok(ts) => {
            let z = ts.to_zoned(TimeZone::system());
            let d = z.date();
            let t = z.time();
            format!(
                "{}-{:02}-{:02} {:02}:{:02}:{:02}",
                d.year(),
                d.month(),
                d.day(),
                t.hour(),
                t.minute(),
                t.second()
            )
        }
        Err(_) => String::new(),
    }
}

/// 自 1970-01-01 的天数 → (年, 月, 日)（Howard Hinnant civil_from_days，UTC）。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    // **转发到 [`crate::core::datetime::civil_from_days`]**：公历换算是典型的
    // "抄错一位不报错、只在某年某月的边界上算错一天"的东西 —— 本文件原先有一份
    // 私有副本，`core::shell` 算"保存的图片文件名带什么日期"时又想要一份。
    // 统一到 core 那份（带 1900~2100 整轮回环测试）。
    datetime::civil_from_days(z)
}

// ⚠️ 这里原来有 `est_btn_w`（按字符宽度**估算**按钮渲染宽度的辅助函数），是
// 手搓浮窗定位链的一环。收藏面板与分享面板现在都用原生 `Flyout`（位置由框架
// 按真实控件几何计算），估算链整体作废，函数已删除。

/// 操作失败摘要（按钮宽度有限，取错误前缀 + 省略号）。
/// 不再用"失败（未登录）"这种固定误导文案——未登录时按钮已禁用，
/// 走到 Error 的都是"已登录但请求被拒"（如 B 站 -403 风控），如实显示原因。
/// **错误信息宽度放宽**：评论加载失败等场景误报"失败(HTTP r…)"根本看不到
/// 具体原因（用户反馈）。压缩到前 88 字符（约 280px 内），关键状态码/关键词
/// （HTTP 4xx / -412 / 风控 / 超时）完整可读。
fn err_summary(e: &str) -> String {
    let trimmed = e.trim();
    if trimmed.is_empty() {
        "失败".to_string()
    } else {
        let head: String = trimmed.chars().take(88).collect();
        format!("失败: {head}")
    }
}

/// 「最近换源原因」诊断行的单测。
///
/// 这行存在的理由就是用户发的那张截图：「本轮换源 14 次」旁边什么原因都没有。
/// 两种状态都必须正确：**有原因** → 原样透传内核字符串（不改写成第二套说法）；
/// **没换过**（内核约定空串）→ 整行不渲染，不用"未知/0"占位。
#[cfg(test)]
mod switch_reason_tests {
    use super::*;

    #[test]
    fn reason_is_passed_through_verbatim() {
        let kernel = "a.bilivideo.com → b.bilivideo.com：starving(前向0.8s<2.0s 持续3.2s)";
        assert_eq!(
            switch_reason_text(kernel).as_deref(),
            Some(kernel),
            "必须原样展示内核给的原因（宿主不拼第二套说法）"
        );
        // 用户会看到的那一行（人工核对文案用：
        // `cargo test --bin bili-rs switch_reason -- --nocapture`）
        println!(
            "{SWITCH_REASON_LABEL}    {}",
            switch_reason_text(kernel).unwrap_or_default()
        );
        // 首尾空白（内核理论上不会给，但配置/日志拼接过就可能）清掉，中间不动
        assert_eq!(
            switch_reason_text("  a → b：stalled  ").as_deref(),
            Some("a → b：stalled")
        );
    }

    #[test]
    fn no_reason_renders_no_row() {
        // 内核："空串 = 本轮还没换过" → 不渲染（「本轮换源 0 次」已说明这件事）
        assert_eq!(switch_reason_text(""), None);
        assert_eq!(switch_reason_text("   "), None);
        assert_eq!(switch_reason_text("\r\n\t"), None);
        // 标签本身也钉住：单测要能断言"用户看到的就是这一行"
        assert_eq!(SWITCH_REASON_LABEL, "最近换源原因");
        println!("（未换源时该节只有「本轮换源    0 次」，不出现「{SWITCH_REASON_LABEL}」行）");
    }
}

/// 「缓冲中」转圈判据的单测。
///
/// 覆盖用户 2026-09-14 反馈的两个方向：源侧等待**一闪即过**（读失败 → 300ms 后
/// 重试成功，画面一直在推进）必须**不**显示转圈；位置**持续冻结**（真的卡住）
/// 必须显示——不能为了消掉闪烁把"真的缓冲"一起屏蔽掉。
#[cfg(test)]
mod ui_busy_percent_tests {
    use super::*;

    /// **锚定真机证据**：`[perf][CLIENT][1s]` 里被投诉的那一秒是
    /// `n=61 avg=15.52ms`，对应 UI 线程一秒内被 tick 吃掉
    /// `61 × 15.52 = 946.7ms` → **94.7%**。
    ///
    /// 这条断言把"跟手度"这个词钉死在一个可复算的数字上：以后任何人改了这个
    /// 公式（例如误把除 1000 写成别的），测试立刻失败，而不是等到用户再体感
    /// 一轮才发现诊断面板上的百分比是假的。
    #[test]
    fn matches_recorded_field_sample() {
        let pct = ui_busy_percent(61, 15.52);
        assert!(
            (pct - 94.672).abs() < 0.01,
            "n=61 avg=15.52ms 必须算成 94.67%，实际 {pct}"
        );
    }

    /// 修复的**目标形态**：视频 25fps 时，若每帧栅栏回到亚毫秒级，
    /// 60fps 满频下每拍约 1.5ms → UI 占用约 9%，远低于 25% 的"跟手"线。
    ///
    /// 这条断言固定了"修好了长什么样"，避免把"改善"误当"修好"。
    #[test]
    fn healthy_after_fence_fix() {
        // 修复后设想：60 拍/秒，每拍 1.5ms（含栅栏 <1ms）。
        let pct = ui_busy_percent(60, 1.5);
        assert!((pct - 9.0).abs() < 1e-9);
        assert!(pct < 25.0, "修复后应 comfortably 落在跟手区间");

        // 120Hz 屏满频：120 拍 × 1.5ms = 180ms/s = 18%，一帧预算 8.33ms 仍有余量。
        let pct_120 = ui_busy_percent(120, 1.5);
        assert!(pct_120 < 25.0);
    }

    /// 回归指纹：修复前那种"每拍撞 15.625ms 时钟粒度"的形态必须被判为饱和。
    #[test]
    fn poll_style_fence_shows_as_saturated() {
        // 60 拍全慢：几乎整秒被吃掉。
        assert!(ui_busy_percent(60, 15.5) > 90.0);
        // 30fps 素材 + 每帧一次 15.5ms 栅栏：30 × 15.5 = 465ms → 46.5%，
        // 已经越过"能感觉到滞后"的线。
        assert!(ui_busy_percent(30, 15.5) > 25.0);
    }

    /// 空闲/暂停时 `take_ticks()` 可能给出 0 拍，不得除零、不得报负数。
    #[test]
    fn idle_sample_is_zero() {
        assert_eq!(ui_busy_percent(0, 0.0), 0.0);
        assert_eq!(ui_busy_percent(0, 15.0), 0.0);
    }

    /// 松手判据必须落在"有界延迟"区间里。
    ///
    /// 这条守卫的是**松手 seek 延迟**：旧实现写死 `value_age > 600` 且只靠
    /// 500ms 轮询链判定，松手到真正下发 seek 的等待 = `600ms + 0~500ms 相位`
    /// （真机实测 16 次，均值 880ms，最坏 1073ms）。现在改为短定时器 +
    /// 同一个常量，任何一边失效都会让实测延迟重新变长。
    #[test]
    fn drag_release_latency_is_bounded() {
        assert!(
            DRAG_RELEASE_IDLE_MS < 300,
            "超过 300ms 就回到'松手后能明显感到停顿'的区间（旧值是 600）"
        );
        assert!(
            DRAG_RELEASE_IDLE_MS >= 120,
            "过小会把 Slider 值流里的重复/回摆（实测 [drag] 间隔 p90=45ms）误判成松手"
        );
    }
}

#[cfg(test)]
mod buffering_spinner_tests {
    use super::*;

    /// 按 `poll_tick` policy 段的规则，把一串「本 tick 位置是否推进」采样折成
    /// `stall_ticks` 的取值：推进即清零，未推进累加。
    fn fold_frozen(moves: &[bool]) -> u32 {
        moves
            .iter()
            .fold(0u32, |frozen, moved| if *moved { 0 } else { frozen + 1 })
    }

    #[test]
    fn transient_wait_blip_keeps_spinner_hidden() {
        // `transient_wait` 一闪即过时位置一直在推进 → 冻结计数恒 0 → 不显示转圈。
        let moves = [true, true, true, true, true, true];
        assert_eq!(fold_frozen(&moves), 0);
        assert!(!buffering_spinner_visible(true, fold_frozen(&moves)));
    }

    #[test]
    fn single_frozen_tick_stays_below_threshold() {
        // 只冻结 1 个 tick（≈500ms，低于 BUFFERING_FROZEN_TICKS）就恢复 → 不显示；
        // 阈值下沿必须仍然沉默，否则用户看到的还是"时不时闪一下"。
        assert_eq!(fold_frozen(&[true, false, true]), 0); // 恢复推进 → 清零
        assert_eq!(fold_frozen(&[true, false]), 1); // 冻结 1 tick
        assert!(!buffering_spinner_visible(true, 1));
        assert!(!buffering_spinner_visible(true, BUFFERING_FROZEN_TICKS - 1));
    }

    #[test]
    fn sustained_stall_shows_spinner() {
        // 位置持续不推进（真的卡住）→ 达到阈值 → 显示，并且一直显示到恢复推进。
        let moves = [true, false, false, false];
        let frozen = fold_frozen(&moves);
        assert_eq!(frozen, 3);
        assert!(buffering_spinner_visible(true, frozen));
        assert!(buffering_spinner_visible(true, u32::MAX));
    }

    #[test]
    fn paused_or_unstarted_never_shows_spinner() {
        // 暂停 / 未开播时位置本来就不推进，但不能转圈（恢复推进由上面判据管）。
        assert!(!buffering_spinner_visible(false, 0));
        assert!(!buffering_spinner_visible(false, u32::MAX));
    }
}

/// `auto_qn`（自动画质模式）**来源隔离**的单测。
///
/// 固化的是这个缺陷：policy 的自动降档与"用户手动选档"共用一条写 `auto_qn`
/// 的路径，而那条路径无条件 `set(false)` → **自动降一次档就把自动模式关掉**，
/// `policy::decide` 第 3/4 步的 `auto_quality` 门禁自此全部失效，ABR 静默停摆
/// （用户可见：自动降过一次画质后就再也不自动了，网络恢复也不升回去）。
///
/// 判据本体是纯函数 [`auto_qn_after_request`]（唯一的写入决策点），这里把它与
/// `policy::decide` 串起来断言端到端语义。
#[cfg(test)]
mod auto_qn_tests {
    use super::*;
    use crate::playback::policy;

    /// 基准快照：1080P（3.0M + 0.256M 音频）、供给≈需求、缓冲 5s、窗口未满。
    /// 与 `policy::tests::base()` 同口径；policy 的快照字段变动时这里会一起
    /// 编译失败（强制同步），不要改成 `..Default::default()` 之类的宽松写法。
    fn snap() -> policy::Snapshot {
        let demand = policy::qn_demand_bps(80) + policy::AUDIO_DEMAND_BPS;
        let side = |window_bytes: u64, est_bps: f64| policy::StreamSide {
            window_bytes,
            est_bps,
            stalled_sec: 0.5,
            in_flight: 1,
            // 基准 = 「还在下载中」（见 policy 测试里同名字段的注释）。
            whole_file_cached: false,
        };
        policy::Snapshot {
            playing: true,
            seek_locked: false,
            diag_trusted: true,
            auto_quality: true,
            notice_active: false,
            since_open_sec: 30.0,
            candidate_count: 3,
            supply_bps: demand,
            link_estimate_bps: None,
            adaptive_supply_bps: None,
            adaptive_host: String::new(),
            active_host: String::new(),
            adaptive_latency_ms: None,
            demand_bps: demand,
            measured_video_demand_bps: None,
            current_qn: 80,
            max_qn: 116,
            qualities: vec![
                (116, "1080P60".into()),
                (80, "1080P".into()),
                (64, "720P".into()),
                (32, "480P".into()),
                (16, "360P".into()),
            ],
            video: side(2_000_000, 350.0 * 1024.0),
            video_ahead_bytes: Some(2_000_000),
            video_read_ahead_bytes: 32 * 1024 * 1024,
            audio: side(1_500_000, 32.0 * 1024.0),
            frozen_ticks: 0,
            starving_ticks: 0,
            healthy_ticks: 0,
            recovered_ticks: 0,
            since_switch_ms: u64::MAX,
            since_downshift_ms: u64::MAX,
            since_upshift_ms: u64::MAX,
            since_reopen_ms: u64::MAX,
        }
    }

    /// 弱网快照：供给 100KB/s、视频缓冲 0.27s → `policy` 必判降档。
    fn weak_snapshot() -> policy::Snapshot {
        let mut s = snap();
        s.supply_bps = 100.0 * 1024.0;
        s.video.window_bytes = 100_000;
        s.starving_ticks = policy::STARVE_TICKS;
        s
    }

    /// **核心断言**：policy 的来源一律不改 `auto_qn`（`None` = 保持原值）；
    /// 只有用户的显式选择才改写它。
    #[test]
    fn policy_action_never_touches_auto_mode() {
        assert_eq!(
            auto_qn_after_request(64, QnSource::Policy),
            None,
            "policy 自动降档不得改动自动模式"
        );
        assert_eq!(
            auto_qn_after_request(116, QnSource::Policy),
            None,
            "policy 自动升档同样不得改动"
        );
        assert_eq!(
            auto_qn_after_request(64, QnSource::Manual),
            Some(false),
            "用户手动选具体档位 = 用户定规：关自动"
        );
        assert_eq!(
            auto_qn_after_request(AUTO_QN, QnSource::Manual),
            Some(true),
            "用户点「自动」→ 进自动模式"
        );
    }

    /// **核心断言（端到端）**：policy 自动降档之后 `auto_qn` 仍为 true，且网络
    /// 恢复后**仍能继续自动升档**（修复前：降档把 `auto_qn` 置 false → 永不升档）。
    #[test]
    fn after_policy_downshift_abr_still_upshifts() {
        // ① 宿主当前处于自动模式（来自设置页/菜单，与 policy 无关）
        let mut auto_qn = true;
        // ② 弱网 → policy 产出降档 → 按 Policy 来源应用（不得改动 auto_qn）
        let weak = weak_snapshot();
        match policy::decide(&weak) {
            policy::Action::Downshift { .. } => {}
            other => panic!("弱网应产出降档，got {other:?}"),
        }
        if let Some(next) = auto_qn_after_request(64, QnSource::Policy) {
            auto_qn = next;
        }
        assert!(auto_qn, "policy 自动降档后必须仍在自动模式（否则 ABR 静默停摆）");
        // ③ 网络恢复：用同一份 auto_qn → 升档必须**仍然发生**
        let mut healthy = snap();
        healthy.auto_quality = auto_qn;
        healthy.supply_bps = 20.0 * 1_000_000.0;
        healthy.video.window_bytes = 8 * 1024 * 1024;
        healthy.healthy_ticks = policy::HEALTHY_TICKS;
        healthy.since_downshift_ms = 150_000;
        match policy::decide(&healthy) {
            policy::Action::Upshift { to_qn } => assert_eq!(to_qn, 116),
            other => panic!("自动模式仍在 → 后续升档必须发生，got {other:?}"),
        }
        // 对照组：这行就是修复前的行为——自动模式一被关掉，升档立刻消失。
        healthy.auto_quality = false;
        assert_eq!(
            policy::decide(&healthy),
            policy::Action::Hold,
            "自动模式被关 = policy 从此不再动作（这正是要修的缺陷）"
        );
    }

    /// 回归：用户手动选具体档位 → `auto_qn` 变 false，且 policy **不再自动改**。
    #[test]
    fn manual_pick_disables_auto_and_policy_stops_adjusting() {
        let mut auto_qn = true;
        if let Some(next) = auto_qn_after_request(64, QnSource::Manual) {
            auto_qn = next;
        }
        assert!(!auto_qn, "用户手动选档必须关掉自动模式（用户定规，不容许被自动改回）");
        // 手动档位下：网络再好也不升
        let mut fast = snap();
        fast.auto_quality = auto_qn;
        fast.supply_bps = 20.0 * 1_000_000.0;
        fast.video.window_bytes = 8 * 1024 * 1024;
        fast.healthy_ticks = policy::HEALTHY_TICKS;
        fast.since_downshift_ms = 150_000;
        assert_eq!(policy::decide(&fast), policy::Action::Hold, "手动档位下不得自动升档");
        // 网络再差也不降（提示仍可显示，那是另一条判据）
        let mut weak = weak_snapshot();
        weak.auto_quality = auto_qn;
        assert!(
            !matches!(policy::decide(&weak), policy::Action::Downshift { .. }),
            "手动档位下不得自动降档"
        );
    }

    /// 用户点「自动」→ 重新接管；此后 policy 的动作也不再把它关掉（来源隔离）。
    #[test]
    fn manual_auto_selection_reenables_and_policy_resumes() {
        assert_eq!(auto_qn_after_request(AUTO_QN, QnSource::Manual), Some(true));
        // 接管后立刻能动作：弱网 → 降档
        let weak = weak_snapshot();
        assert!(matches!(
            policy::decide(&weak),
            policy::Action::Downshift { .. }
        ));
        // 且这次降档（来源 = policy）不会再把自动模式关掉
        assert_eq!(auto_qn_after_request(32, QnSource::Policy), None);
    }
}

/// 诊断浮窗**尺寸与列宽**的单测。
///
/// 这一组测试把"面板不小到溢出、也不小到放不下数值表"从"看截图的感觉"变成可复算的
/// 断言：任何一处常量被改坏（面板下限、滚动条沟槽、数值列宽……）都会立刻失败。
#[cfg(test)]
mod diag_panel_layout_tests {
    use super::*;

    /// 改前的固定尺寸（420 宽 / 滚动区 380）：作为"默认必须更大"的比较基线。
    const OLD_WIDTH: f64 = 420.0;
    const OLD_SCROLL_H: f64 = 380.0;

    #[test]
    fn panel_grows_with_the_video_area_and_stays_inside_it() {
        // 典型 720p 窗口：比旧版宽 70%，滚动区更高
        let (w, h) = diag_panel_size(1280.0, 720.0);
        assert!(w > OLD_WIDTH * 1.3, "面板默认必须明显更宽（{w} vs {OLD_WIDTH}）");
        assert!(diag_scroll_height(h) > OLD_SCROLL_H, "滚动区默认必须更高");
        // 宽高都是单调的：窗口变大不会让面板变小
        let (w2, h2) = diag_panel_size(1600.0, 900.0);
        assert!(w2 >= w && h2 >= h);
        assert_eq!((w2, h2), (DIAG_PANEL_MAX_W, 648.0), "宽会先触上限 880");
        // 首帧（还没测出尺寸）取的下限：仍然比旧版宽
        let (w0, h0) = diag_panel_size(0.0, 0.0);
        assert_eq!((w0, h0), (DIAG_PANEL_MIN_W, DIAG_PANEL_MIN_H));
        assert!(w0 > OLD_WIDTH);
        // 一排视频区尺寸：面板永远比视频区小 2×间距 → 小窗口不溢出
        for (area_w, area_h) in [
            (320.0, 240.0),
            (700.0, 400.0),
            (960.0, 540.0),
            (1280.0, 720.0),
            (2560.0, 1440.0),
        ] {
            let (w, h) = diag_panel_size(area_w, area_h);
            assert!(
                w <= area_w - 2.0 * DIAG_PANEL_MARGIN + 1e-9,
                "{area_w} 宽的视频区里放下 {w} 宽的面板"
            );
            // 高度方向的"不溢出"只在视频区放得下最小可用面板时才有意义：
            // 低于 外壳 92 + 滚动区下限 180 + 2×间距 = 304 DIP 时，面板已经到最小体量。
            if area_h >= DIAG_PANEL_CHROME_H + DIAG_SCROLL_MIN_H + 2.0 * DIAG_PANEL_MARGIN {
                assert!(
                    diag_scroll_height(h) + DIAG_PANEL_CHROME_H
                        <= area_h - 2.0 * DIAG_PANEL_MARGIN + 1e-9,
                    "{area_h} 高的视频区里放下 {h} 高的面板"
                );
            }
            assert!(diag_scroll_height(h) >= DIAG_SCROLL_MIN_H);
        }
    }

    #[test]
    fn content_width_reserves_the_overlay_scrollbar_gutter() {
        // 恒等式：内容列宽 + 滚动条沟槽 + 左右内边距 == 面板宽
        for panel_w in [DIAG_PANEL_MIN_W, 717.0, DIAG_PANEL_MAX_W] {
            assert!(
                (diag_content_width(panel_w) + DIAG_SCROLLBAR_GUTTER + 2.0 * DIAG_PANEL_PAD
                    - panel_w)
                    .abs()
                    < 1e-9,
                "沟槽必须真的从内容宽度里扣掉（面板 {panel_w}）"
            );
        }
        // 沟槽为 0 就等于"文本可以排到覆盖式滚动条底下"——真机截图里被切的 `ms`
        // 就是这么来的，所以这里连"常量本身"一起钉住。
        assert!(DIAG_SCROLLBAR_GUTTER >= 12.0, "覆盖式滚动条展开约 12~16 DIP");
    }

    #[test]
    fn widest_metric_row_fits_the_narrowest_panel() {
        // `tick 分解`：标签列 + 间距 + 5 个数值列 + 4 个列间距
        let widest_row = DIAG_LABEL_W + DIAG_LABEL_GAP + 5.0 * DIAG_NUM_W + 4.0 * DIAG_NUM_GAP;
        let narrowest_content = diag_content_width(DIAG_PANEL_MIN_W);
        assert!(
            widest_row < narrowest_content,
            "最宽的数值表（{widest_row}）必须放得进最窄面板的内容列（{narrowest_content}）"
        );
        // 留出的余量至少 8%（不是"刚好卡住"——刚好卡住正是旧面板被切的成因）
        assert!(
            widest_row <= narrowest_content * 0.92,
            "余量不足：{widest_row} vs {narrowest_content}"
        );
        // 值列（标签之外的可用宽）也不会比数值表窄
        let value_column = narrowest_content - DIAG_LABEL_W - DIAG_LABEL_GAP;
        assert!(value_column >= widest_row - DIAG_LABEL_W - DIAG_LABEL_GAP);
    }

    #[test]
    fn scroll_height_has_a_floor_and_tracks_the_panel() {
        assert_eq!(diag_scroll_height(DIAG_PANEL_MIN_H), 328.0);
        assert_eq!(diag_scroll_height(200.0), DIAG_SCROLL_MIN_H, "再矮也留底");
        assert!(diag_scroll_height(980.0) > diag_scroll_height(420.0));
    }
}

/// 诊断面板**数值格文本**的单测（present 分布 / 面板·合成 / 叠加上传 三行）。
///
/// 这一组钉住的是两条"看起来像正常数字"的边界：
/// * `present_calls == 0` —— 均值/最大**必须**是 `—`，不能是 `0.00`（`0.00` 会被
///   读成"present 很快"，与"没有采样"是完全相反的两件事）；
/// * `frame_stats_available == false` —— 三格**必须**是 `(不可用)`，不能是数字
///   （内核对这三项保持上次读数，当真值看会误导）。
///
/// 另外把"文本放得进 52 DIP 的数值列"变成可复算的断言：超宽会被裁掉，而**裁掉
/// 之后它仍然看着像一个真数字**——这是面板上唯一无法靠肉眼发现的错误形态。
#[cfg(test)]
mod diag_metric_text_tests {
    use super::*;

    /// 数值列放得下的字符数（保守取 6：`DIAG_NUM_W` = 52 DIP，Consolas 13 的
    /// 单字符步进按注释约 7.9 DIP）。
    const FIT_CHARS: usize = 6;

    #[test]
    fn present_readings_need_samples_before_they_show_a_number() {
        // 没有采样：不给数字（`0.00` 会被读成"很快"）
        assert_eq!(present_mean_ms_text(0, Duration::ZERO), DIAG_NO_SAMPLE);
        assert_eq!(present_max_ms_text(0, Duration::ZERO), DIAG_NO_SAMPLE);
        assert_ne!(present_mean_ms_text(0, Duration::ZERO), "0.00");
        assert_ne!(present_max_ms_text(0, Duration::ZERO), "0.00");
        // 有采样：均值 = 累计耗时 ÷ 累计次数（2ms / 4 次 = 0.50ms）
        assert_eq!(
            present_mean_ms_text(4, Duration::from_micros(2_000)),
            "0.50"
        );
        assert_eq!(
            present_max_ms_text(4, Duration::from_micros(14_550)),
            "14.55"
        );
    }

    #[test]
    fn present_distribution_row_shows_all_five_fields() {
        // calls == 0：均值/最大是占位，三个计数是真 0（确实是"0 次"，不是无采样）
        let zero = TickBreakdown::default();
        let cells = present_dist_cells(&zero);
        assert_eq!(cells.len(), 5, "均值/最大/>1ms/>8ms/总次数 一项不少");
        assert_eq!(cells[0].0, DIAG_NO_SAMPLE);
        assert_eq!(cells[1].0, DIAG_NO_SAMPLE);
        assert_eq!(cells[2].0, "0");
        assert_eq!(cells[3].0, "0");
        assert_eq!(cells[4].0, "0", "总次数就是均值的分母");
        assert_eq!(cells[4].1, "总次数");

        // 真机 498 秒的量级：均值 0.41 / 最大 14.55 / 117 次超 1ms / 3 次超 8ms
        let bd = TickBreakdown {
            present_calls: 498,
            present_total: Duration::from_micros(204_180), // 498 × 0.410ms
            present_max: Duration::from_micros(14_550),
            present_over_1ms: 117,
            present_over_8ms: 3,
            ..Default::default()
        };
        let cells = present_dist_cells(&bd);
        assert_eq!(cells[0].0, "0.41");
        assert_eq!(cells[1].0, "14.55");
        assert_eq!(cells[2].0, "117");
        assert_eq!(cells[3].0, "3");
        assert_eq!(cells[4].0, "498");
    }

    #[test]
    fn frame_stats_gate_hides_the_stale_readouts() {
        // 不可用 → 三格都是占位文本，**一个数字都不许出现**
        let stale = TickBreakdown {
            frame_stats_available: false,
            display_refresh_hz_milli: 120_000,
            presents_per_refresh_milli: 1_000,
            shown_frames_per_refresh_milli: 1_000,
            ..Default::default()
        };
        let cells = panel_sync_cells(&stale);
        assert_eq!(cells.len(), 3);
        for (value, unit) in &cells {
            assert_eq!(value, DIAG_FRAME_STATS_UNAVAILABLE, "列 `{unit}` 不能显示旧读数");
            assert!(
                !value.chars().any(|c| c.is_ascii_digit()),
                "不可用时不能出现数字（列 `{unit}`）"
            );
        }
        // 门禁本身
        assert_eq!(
            frame_stats_readout("120.0".to_string(), false),
            DIAG_FRAME_STATS_UNAVAILABLE
        );
        assert_eq!(frame_stats_readout("120.0".to_string(), true), "120.0");

        // 可用 → 真读数：120000 毫赫兹 = 120.0Hz、千分比 1000/500 = 1.000/0.500 帧
        let live = TickBreakdown {
            frame_stats_available: true,
            display_refresh_hz_milli: 120_000,
            presents_per_refresh_milli: 1_000,
            shown_frames_per_refresh_milli: 500,
            ..Default::default()
        };
        let cells = panel_sync_cells(&live);
        assert_eq!(cells[0].0, "120.0");
        assert_eq!(cells[1].0, "1.000");
        assert_eq!(cells[2].0, "0.500");
        // 掉到 60Hz 的那一档必须看得出来（实测判读：60000 附近 = 切到 60Hz）
        assert_eq!(refresh_hz_text(60_000), "60.0");
        assert_eq!(refresh_hz_text(240_000), "240.0");
    }

    #[test]
    fn overlay_upload_row_shows_uploads_amount_and_skips() {
        // 静态字幕：跳过很多、上传很少（这正是"跳过生效"的形态）
        let bd = TickBreakdown {
            overlay_plane_uploads: 12,
            overlay_plane_upload_bytes: 12_000_000,
            overlay_plane_upload_skips: 1234,
            ..Default::default()
        };
        let cells = overlay_upload_cells(&bd);
        assert_eq!(cells.len(), 3);
        assert_eq!(cells[0].0, "12");
        assert_eq!(cells[1].0, "11.4M"); // 12_000_000 B ÷ 1024²
        assert_eq!(cells[2].0, "1234");
        // 0 次上传（还没上屏过）时量纲仍然自解释
        assert_eq!(overlay_upload_amount_text(0), "0B");
        // 跳过失效跑 1 小时：60fps × 3600s × 8.29MB ≈ 1.79TB
        assert_eq!(overlay_upload_amount_text(1_790_000_000_000), "1.63T");
    }

    #[test]
    fn every_metric_text_fits_its_52_dip_column() {
        // 覆盖设计范围：present 耗时 ≤ 999999ms、vblank 24~480Hz、每 vblank
        // 0~4000‰、累计计数 ≤ 1e15（≈60fps 跑 5 亿小时，远超任何真实会话）。
        let samples = [
            present_mean_ms_text(0, Duration::ZERO),
            present_mean_ms_text(1, Duration::from_micros(1)),
            present_mean_ms_text(1, Duration::from_millis(999)),
            present_mean_ms_text(1, Duration::from_millis(999_999)),
            present_max_ms_text(1, Duration::from_millis(999_999)),
            refresh_hz_text(24_000),
            refresh_hz_text(60_000),
            refresh_hz_text(120_000),
            refresh_hz_text(480_000),
            per_refresh_text(0),
            per_refresh_text(500),
            per_refresh_text(1_000),
            per_refresh_text(4_000),
            count_text(0),
            count_text(117),
            count_text(999_999),
            count_text(1_000_000),
            count_text(999_999_999),
            count_text(1_000_000_000_000),
            overlay_upload_amount_text(0),
            overlay_upload_amount_text(1),
            overlay_upload_amount_text(8_294_400),
            overlay_upload_amount_text(1_790_000_000_000),
            overlay_upload_amount_text(u64::MAX),
            DIAG_NO_SAMPLE.to_string(),
            DIAG_FRAME_STATS_UNAVAILABLE.to_string(),
        ];
        for text in samples {
            assert!(
                text.chars().count() <= FIT_CHARS,
                "`{text}` 放不进 {DIAG_NUM_W} DIP 的数值列（≤ {FIT_CHARS} 字符）"
            );
        }
        // 列名同样要放得下：列名字号 10.5（不是数值的 13/Consolas），
        // ASCII ≈ 5.5 DIP、CJK ≈ 10.5 DIP —— 按 2 个 ASCII 宽计。
        let empty = TickBreakdown::default();
        for (_, unit) in present_dist_cells(&empty)
            .into_iter()
            .chain(panel_sync_cells(&empty))
            .chain(overlay_upload_cells(&empty))
        {
            let units: usize = unit
                .chars()
                .map(|c| if c.is_ascii() { 1 } else { 2 })
                .sum();
            assert!(
                units as f64 * 5.5 <= DIAG_NUM_W,
                "列名 `{unit}` 宽约 {:.1} DIP，放不进 {DIAG_NUM_W} DIP",
                units as f64 * 5.5
            );
        }
        // 三行都不得超过"最宽数值表行"的列数（5 列，布局测试按它算宽度）
        assert!(present_dist_cells(&empty).len() <= 5);
        assert!(panel_sync_cells(&empty).len() <= 5);
        assert!(overlay_upload_cells(&empty).len() <= 5);
    }
}

/// 续播/起播时机的两个纯判据（任务 A 第 2/3/4 处收拢点）的单测。
///
/// 固化的缺陷：
/// * `play_dispatch` —— 旧实现只在 500ms 轮询采样点才把续播 seek/play 交出去
///   （内核 Ready 后平均白等 250ms），且在 `Opening` 期间把 play 交给内核会被
///   排成 `pending_play` 从 0 开播，抢在续播 seek 之前（真机实测"Ready 后先播
///   0.4s、宿主 0.45s 后才 seek 到 69s"）。判据只在「内核还在拉流 **且** 有
///   续播目标」时推迟并记欠账，其余一切场合照旧立即 play。
/// * `resume_seek_action` —— 同一续播会话里重复发 seek 不是"去重命中"而是
///   在 playback worker 里**再排一次队**（预滚 5s 之后从头再来一遍）。
#[cfg(test)]
mod resume_dispatch_tests {
    use super::*;
    use erika::core::PlayerState;

    #[test]
    fn opening_with_resume_target_defers_play() {
        // 内核还在拉流 + 有续播目标（69s）→ 不能排 pending_play，改记欠账：
        // 「先播 0.4s 再 seek 到 69s」的白播（代价是把 seek 推后 0.45s）从源头消失。
        assert_eq!(
            play_dispatch(PlayerState::Opening, 69.0),
            PlayDispatch::DeferUntilReady
        );
    }

    #[test]
    fn opening_without_resume_target_plays_now() {
        // 没有续播目标（首播 / 从 0 开始）→ 立刻 play 无妨：pending_play 从
        // 0 起跑正是要的语义，不需要欠账。
        assert_eq!(
            play_dispatch(PlayerState::Opening, 0.0),
            PlayDispatch::Now
        );
        assert_eq!(
            play_dispatch(PlayerState::Opening, 1.0),
            PlayDispatch::Now // 边界：≤1s 视为"没有续播目标"（与 resume_seek_action 同口径）
        );
    }

    #[test]
    fn ready_state_plays_now_even_with_resume_target() {
        // 内核已就绪：探测链在同一拍先 seek 归位再 play（顺序由
        // `resume_when_ready` 保证），play 本身不再需要推迟。
        assert_eq!(
            play_dispatch(PlayerState::Ready, 69.0),
            PlayDispatch::Now
        );
        assert_eq!(
            play_dispatch(PlayerState::Paused, 69.0),
            PlayDispatch::Now
        );
    }

    #[test]
    fn first_seek_is_sent() {
        assert!(resume_seek_action(69_000, false, false));
    }

    #[test]
    fn duplicate_seek_in_same_session_is_skipped() {
        // 已为同一目标发过 → 不重发：worker 里再排一次队会在第一次的预滚
        // （实测约 5.1s）跑完之后从头再做一遍。
        assert!(!resume_seek_action(69_000, true, false));
    }

    #[test]
    fn playback_position_correction_forces_duplicate_seek() {
        // 播放中纠偏（位置真的落在别处）：去重让位，必须发。
        assert!(resume_seek_action(69_000, true, true));
    }

    #[test]
    fn first_frame_near_target_never_seeks_even_forced() {
        // 目标 ≤ 1s（首帧附近）：为 1 秒的位移付一次完整的解码器 flush +
        // 关键帧回退 + 丢帧追帧，得不偿失——这处边界连 force 也压不住。
        assert!(!resume_seek_action(900, true, true));
        assert!(!resume_seek_action(1_000, false, false));
        assert!(!resume_seek_action(1_000, true, true));
    }
}

/// 两处卡片 hover 接线的状态判据（任务 B）的单测。
///
/// 固化的缺陷：
/// * 不带身份的退出载荷（`None`）会误清新卡的归属——指针从 A 移到 B 时
///   A 的 `exited` 可能迟于 B 的 `entered` 到达（快速划过），`None` 会把
///   B 的新归属清掉，表现为"划过一张卡、高亮全灭"。
/// * 带列表位置的 key（`"{bvid}-{i}"`）在列表项增删时后段 key 全变 →
///   原生控件重建、hover 状态跟着抖（"索引漂移 → hover 高亮错位"）。
#[cfg(test)]
mod hover_state_tests {
    use super::*;

    #[test]
    fn entering_a_card_claims_ownership() {
        assert_eq!(hover_owner_after(None, "BV1", true), Some("BV1".to_string()));
        // 已有归属时进入另一张卡 → 新卡胜（指针真的在它上面）
        assert_eq!(
            hover_owner_after(Some("BV1"), "BV2", true),
            Some("BV2".to_string())
        );
    }

    #[test]
    fn leaving_the_owned_card_clears_it() {
        assert_eq!(hover_owner_after(Some("BV1"), "BV1", false), None);
        assert_eq!(hover_owner_after(None, "BV1", false), None);
    }

    #[test]
    fn late_exit_does_not_clear_the_new_owner() {
        // 核心竞态案例：B 的 entered 先到（归属 → BV2），随后 A 的 exited 才到
        //（载荷 BV1, false）→ 归属必须**保持** BV2，不能因为"A 离开了"就把
        // 整列高亮灭掉。
        assert_eq!(
            hover_owner_after(Some("BV2"), "BV1", false),
            Some("BV2".to_string())
        );
    }

    #[test]
    fn hovered_means_ownership_matches_this_card() {
        assert!(card_hovered(Some("BV1"), "BV1"));
        assert!(!card_hovered(Some("BV2"), "BV1"));
        assert!(!card_hovered(None, "BV1"));
    }

    #[test]
    fn stable_key_is_bvid_without_position() {
        // 同一 bvid 无论在第几个位置都是同一个 key（与索引无关）；
        // 互异 bvid 的 key 互异（数据侧去重后 key 集合即唯一）。
        assert_eq!(stable_hover_key("BV1"), "BV1");
        assert_eq!(stable_hover_key("BV1"), stable_hover_key("BV1"));
        assert_ne!(stable_hover_key("BV1"), stable_hover_key("BV2"));
    }
}

/// 任务 ①（字幕按钮显隐）与任务 ②（进度条画面预览）抽出的纯函数单测。
///
/// 固化语义：
/// * **无轨显隐判据**：完全无字幕（连 AI 也没有）→ 不显示按钮（用户补充需求，
///   替代旧的"禁用态灰 CC"）。
/// * **秒 → (帧,页,x,y)**：`frame_index_at`（秒→帧）→ `page_xy`（帧→页内坐标）
///   的组合必须固定，防止两处接线各自实现一遍、语义漂移。
/// * **hover 换算**：`x / 宽度 × 时长`，越界夹到 [0, duration]（"鼠标放哪指哪"）。
/// * **气泡上移量**：带图动态（图片高 + 余量），纯时间回退固定 40。
#[cfg(test)]
mod sprite_ui_tests {
    use super::*;

    /// 真实规格的迷你计划：**2 页 × 2×2 网格 = 8 格**，每格 5s。
    ///
    /// `index` 长度**必须等于总格数**（`images.len() * img_x_len * img_y_len`）——
    /// `page_xy` 对越界帧号返回 `None`，`index` 比格子多就会让"末格"那一帧查不到
    /// 坐标。旧版这里写 10 项（`0..10`）而网格只有 8 格，是**测试数据自身不自洽**，
    /// 不是实现问题；改为 8 项后 `frame 7 = 页 1 格 (1,1)` 才是真正的末格。
    fn plan_2x2() -> SpritePlan {
        SpritePlan {
            img_x_len: 2,
            img_y_len: 2,
            img_x_size: 160,
            img_y_size: 90,
            images: vec!["p0".into(), "p1".into()],
            index: (0..8).map(|i| i * 5).collect(),
            // 测试计划不降采样：格子尺寸即原图尺寸，无需 CDN 缩放参数。
            cdn_page_size: None,
        }
    }

    // ── 任务 ①：无轨显隐判据 ──

    #[test]
    fn subtitle_visible_false_when_no_tracks_at_all() {
        // 完全空白（无人工、无 AI）→ 不显示按钮
        assert!(!subtitle_button_visible(0));
    }

    #[test]
    fn subtitle_visible_true_with_any_track_including_ai_only() {
        // 只有 AI 字幕也算"有轨"→ 显示（用户：连 AI 字幕都没有才算空白）
        assert!(subtitle_button_visible(1));
        assert!(subtitle_button_visible(2)); // 人工 + AI
        assert!(subtitle_button_visible(10));
    }

    // ── 任务 ②：秒 → (帧, 页, x, y) 组合 ──

    #[test]
    fn sprite_target_none_without_plan_or_out_of_range() {
        assert_eq!(sprite_target(None, 0.0), None, "无计划 → None（降级纯时间）");
        let plan = plan_2x2();
        assert_eq!(sprite_target(Some(&plan), -1.0), None, "负秒 < 首格 → None");
        // 0s → 帧 0 → 页 0 格 (0,0)
        assert_eq!(sprite_target(Some(&plan), 0.0), Some((0, 0, 0, 0)));
    }

    #[test]
    fn sprite_target_maps_secs_through_frame_and_grid() {
        let plan = plan_2x2();
        // 5s → 帧 1 → 页 0 格 (1,0)；7.4s 向下取到 5s 的格（不变）
        assert_eq!(sprite_target(Some(&plan), 5.0), Some((1, 0, 1, 0)));
        assert_eq!(sprite_target(Some(&plan), 7.4), Some((1, 0, 1, 0)));
        // 10s → 帧 2 → 页 0 格 (0,1)；20s → 帧 4 → 页 1 格 (0,0)（跨页）
        assert_eq!(sprite_target(Some(&plan), 10.0), Some((2, 0, 0, 1)));
        assert_eq!(sprite_target(Some(&plan), 20.0), Some((4, 1, 0, 0)));
        // 超出末帧（共 8 格，末帧 7 = 页 1 格 (1,1)）→ 钳到最后格（上游行为）
        assert_eq!(sprite_target(Some(&plan), 99.0), Some((7, 1, 1, 1)));
    }

    // ── 任务 ②：hover 换算（"鼠标放哪指哪"）──

    #[test]
    fn hover_secs_maps_x_ratio_to_duration() {
        // 100s 视频、进度条宽 1000：x=250 → 25s
        assert_eq!(hover_secs_at(250.0, 1000.0, 100.0), Some(25.0));
        assert_eq!(hover_secs_at(0.0, 1000.0, 100.0), Some(0.0));
        assert_eq!(hover_secs_at(1000.0, 1000.0, 100.0), Some(100.0));
    }

    #[test]
    fn hover_secs_clamps_out_of_range_x() {
        assert_eq!(hover_secs_at(-50.0, 1000.0, 100.0), Some(0.0), "左越界夹到 0");
        assert_eq!(
            hover_secs_at(5000.0, 1000.0, 100.0),
            Some(100.0),
            "右越界夹到 duration"
        );
    }

    #[test]
    fn hover_secs_none_when_geometry_unknown() {
        // 宽度未知（首帧未回调）/ 时长未知 → None（调用方回退当前播放位置）
        assert_eq!(hover_secs_at(100.0, 0.0, 100.0), None);
        assert_eq!(hover_secs_at(100.0, 100.0, 0.0), None);
    }

    // ── 任务 ②：气泡上移量 ──

    #[test]
    fn drag_tip_up_scales_with_preview_image() {
        assert_eq!(drag_tip_up(None), 40.0, "纯时间气泡保持旧上移量");
        assert_eq!(drag_tip_up(Some(60.0)), 94.0, "带图 = 图片高 + 34 余量");
        assert_eq!(drag_tip_up(Some(120.0)), 154.0);
    }
}

/// 评论正文折行 / 截断的契约单测。
///
/// 这些数字（右栏 440、正文 330 DIP、列数由 330 与**当前字号**现算）是一条**跨
/// 三个文件的契约**：栏宽在 `render_body` 的 `outer_cols`，扣减过程写在
/// `COMMENT_BODY_WIDTH` 的文档里，列数由 `comment_text_columns()` 按两者算出。
/// 任何一处单独改都会让"预折行点"与"真实换行点"错开——症状是长 URL 先溢出一行、
/// 「查看更多」的截断行数与用户实际看到的对不上。所以把它钉成单测：改契约时测试
/// 会红，强迫三处一起改。
#[cfg(test)]
mod control_bar_tests {
    use super::*;
    use std::ptr::eq;

    fn col(bvid: &str) -> CollectionVideoModel {
        CollectionVideoModel {
            bvid: bvid.to_string(),
            title: String::new(),
            cover: String::new(),
            duration_secs: 0,
        }
    }

    /// 画质按钮只显示分辨率（用户 2026-09-29："1080P 就显示 1080P 就行了"）。
    ///
    /// 钉住的是**B 站 `accept_description` 的真实形态** —— 那一串形容词是服务端
    /// 下发的，会随 B 站改版增删，所以这里覆盖的是"任意位置出现分辨率 token 就
    /// 取它"，而不是逐条枚举描述文本。
    #[test]
    fn quality_button_shows_resolution_only() {
        for (desc, want) in [
            ("高清 1080P", "1080P"),
            ("超清 4K", "4K"),
            ("超高清 8K", "8K"),
            ("1080P 更高画质", "1080P"),
            ("1080P 60帧", "1080P"),
            ("流畅 360P", "360P"),
            ("清晰 480P", "480P"),
            ("高清 720P", "720P"),
            ("1080P+ 高码率", "1080P"),
        ] {
            assert_eq!(quality_short_name(desc), want, "「{desc}」应缩成「{want}」");
        }
    }

    /// **没有分辨率 token 的档位原样返回**（用户原话："除了那个杜比视界没有那个
    /// 其他的……"）。硬剥会把档位名剥没，按钮上出现空白比多两个字糟糕得多。
    #[test]
    fn quality_without_resolution_keeps_its_name() {
        for desc in ["杜比视界", "HDR 真彩", "自动", "", "  "] {
            assert_eq!(
                quality_short_name(desc),
                desc,
                "「{desc}」里没有分辨率可摘，必须原样保留"
            );
        }
    }

    /// 短名是**原描述的切片**（返回 `&str` 借用），所以带空格的描述也不会被
    /// 悄悄复制出第二份 —— 这条锁住"不改写内容"这个前提。
    #[test]
    fn quality_short_name_borrows_from_input() {
        let owned = String::from("高清 1080P");
        let at = owned.find("1080P").unwrap();
        let got = quality_short_name(&owned);
        assert_eq!(got, "1080P");
        assert!(
            eq(got.as_ptr(), owned[at..].as_ptr()),
            "应借用原串，而不是另造一份"
        );
    }

    /// 合集内的上一集/下一集：三种"没有"都必须落成 `None`。
    ///
    /// **第一集的 `i - 1` 是这里唯一的算术陷阱**（`usize` 下溢会绕到列表末尾，
    /// 于是"上一集"变成最后一集）。`checked_sub` 就是为它准备的。
    #[test]
    fn neighbours_handle_every_position() {
        let list = vec![col("B1"), col("B2"), col("B3")];
        assert_eq!(
            collection_neighbours(&list, "B1"),
            (None, Some("B2".to_string())),
            "第一集没有上一集"
        );
        assert_eq!(
            collection_neighbours(&list, "B2"),
            (Some("B1".to_string()), Some("B3".to_string())),
            "中间集上下都有"
        );
        assert_eq!(
            collection_neighbours(&list, "B3"),
            (Some("B2".to_string()), None),
            "最后一集没有下一集"
        );
        // 不在列表里（接口偶尔不含当前视频）→ 两侧都没有，而不是猜一个
        assert_eq!(collection_neighbours(&list, "BX"), (None, None));
        // 空合集
        assert_eq!(collection_neighbours(&[], "B1"), (None, None));
    }

    /// 单元素合集：两头都没有，按钮两颗都该是灰的。
    #[test]
    fn single_video_collection_has_no_neighbours() {
        let list = vec![col("B1")];
        assert_eq!(collection_neighbours(&list, "B1"), (None, None));
    }
}

#[cfg(test)]
mod window_mode_tests {
    use super::*;

    /// 「铺满窗口」按钮：非全屏只翻侧栏，不碰窗口样式。
    #[test]
    fn panel_toggle_keeps_windowed_mode() {
        assert_eq!(panel_collapse_transition(false, true), (false, true));
        assert_eq!(panel_collapse_transition(false, false), (false, false));
    }

    /// 真全屏下这个按钮是"切到铺满窗口"：退出全屏并收侧栏；再点一次才展开。
    ///
    /// 旧实现只把 `fullscreen` 置 false、却把 `panel_collapsed` 写成请求值，
    /// 而按钮的请求值来自 `panel_is_hidden()`（全屏时恒为 true）—— 于是全屏下
    /// 点它发来的是 `false`，`panel_collapsed` 本来就是 false，视觉上毫无变化，
    /// 用户看到的就是"两个按钮功能一样"。
    #[test]
    fn panel_toggle_switches_fullscreen_to_fill() {
        assert_eq!(panel_collapse_transition(true, false), (false, true));
        assert_eq!(panel_collapse_transition(true, true), (false, true));
    }

    /// 两个按钮各自代表一种姿态：窗口内铺满 ≠ 真全屏，且从全屏切回铺满后
    /// 再点一次必须能展开——不能卡在"永远收起"。
    #[test]
    fn fill_and_fullscreen_are_two_distinct_stops() {
        let (fullscreen, fill) = panel_collapse_transition(true, false);
        assert!(!fullscreen);
        assert!(fill);
        let (fullscreen, fill) = panel_collapse_transition(false, !fill);
        assert!(!fullscreen);
        assert!(!fill);
    }
}

#[cfg(test)]
mod comment_columns_tests {
    use super::*;
    use crate::prefs::font;
    use crate::prefs::font::SCALE_MAX;
    use crate::prefs::font::SCALE_MIN;

    /// 右栏宽度（与 `render_body` 的 `outer_cols` 第二列同值）
    const SIDE_PANEL_W: f64 = 440.0;

    /// 由栏宽推出正文可用宽（DIP）—— 与 [`COMMENT_BODY_WIDTH`] 同源（那串扣减）。
    ///
    /// 两条独立来源必须相等：`COMMENT_BODY_WIDTH` 是注释里写死的那一份，本函数是
    /// 从右栏宽现场算的那一份。相等性由 [`columns_match_side_panel_width`] 守住。
    fn text_width() -> f64 {
        SIDE_PANEL_W - 12.0 * 2.0 - 16.0 - 12.0 * 2.0 - 36.0 - 10.0
    }

    /// 由正文宽推出列数：**按全角字算**（CJK 记 2 列），用**当前字号**的全角字宽。
    ///
    /// ⚠️ 2026-10-04 之前这里用的是 `(w / ASCII_W).round()`，即拿 **ASCII** 的
    /// 平均宽（6.9 DIP）去标定一个以 CJK 为主的栏 —— 每行多算半个全角字，于是
    /// 预折行的满行真实装不下、WinUI 再折一次 → 行尾孤字（用户截图反馈）。
    /// 推导必须按**占绝大多数的行宽的那个字形**来定，见 [`COMMENT_CJK_ADVANCE_AT_14`]。
    fn columns_from_width(w: f64) -> usize {
        columns_at(w, font::scale())
    }

    /// [`columns_from_width`] 的纯函数版本：显式给定缩放系数。
    ///
    /// 测试用它避开"全局字号正在被并发的偏好测试改动"这个不确定性 —— 于是同一组
    /// 断言能覆盖缩放的**两端**。生产路径走 [`columns_from_width`]（读全局），
    /// 两者口径必须一致，由 [`comment_text_columns_matches_formula`] 钉住。
    fn columns_at(w: f64, scale: f64) -> usize {
        let advance = COMMENT_CJK_ADVANCE_AT_14 * scale;
        let usable = w - advance * COMMENT_WRAP_GUARD_RATIO;
        let cjk_per_line = (usable / advance).floor();
        (cjk_per_line as usize) * 2
    }

    /// 注释里写死的正文宽，必须等于从右栏宽现场算出来的那一份。
    #[test]
    fn columns_match_side_panel_width() {
        let w = text_width();
        assert_eq!(
            w, COMMENT_BODY_WIDTH,
            "COMMENT_BODY_WIDTH 必须与右栏宽同源；改右栏宽必须一起改这个常量"
        );
    }

    /// 生产路径（读全局字号）与纯函数版本必须给出同一个列数。
    #[test]
    fn comment_text_columns_matches_formula() {
        let scale = font::scale();
        assert_eq!(
            comment_text_columns(),
            columns_at(text_width(), scale),
            "comment_text_columns() 与 columns_at() 的推导口径必须一致（scale={scale}）"
        );
    }

    /// 默认字号（系数 1.0）下，正文一行必须正好排得下 **23** 个全角字（46 列）——
    /// 这个数字被 2026-10-04 那次孤字行修复钉死过一次，不能再飘。
    #[test]
    fn default_scale_yields_23_cjk_per_line() {
        let cols = columns_at(text_width(), 1.0);
        assert_eq!(
            cols, 46,
            "默认字号下一行必须是 46 列（23 个全角字）：24 个需要 336 DIP > 330，装不下"
        );
        // 护栏的存在**不能**顺手把默认档也削掉一个字 —— 那样等于"为了修大字号档的
        // 余量，把默认档的排版密度改了"，而默认档是绝大多数用户看到的那一档。
        let advance = COMMENT_CJK_ADVANCE_AT_14;
        let no_guard = ((text_width() / advance).floor() as usize) * 2;
        assert_eq!(
            no_guard, cols,
            "护栏不该改变默认字号的列数（无护栏 {no_guard} vs 有护栏 {cols}）"
        );
    }

    /// **预折出来的一行，真实宽度必须装得下** —— 这条是"孤字行"那道 bug 的防线。
    ///
    /// `soft_wrap_column` 先按列宽插 `\n`，WinUI 再按**真实字形** Wrap。两者口径
    /// 只要差一点点，就会出现"预折行真实宽 336 > 可用 330" → WinUI 在预折点之前
    /// 再折一次 → 行尾那个字单独成行（用户 2026-10-04："每次在第二行只出来一个
    /// 字"，几乎每条评论都有）。
    ///
    /// 上下都断言：
    /// - **装得下**（`≤`）：不再被 WinUI 折第二次；
    /// - **不浪费**（`+1 个字 > 可用宽`）：否则说明取值过于保守，白白少排一个字、
    ///   每行右侧留一截空白。
    ///
    /// 只测上界的话，把常量改成一个很小的值也能过；只测下界的话，改成 48 也
    /// 能过（48 列 = 24 字 = 336 DIP > 330，正是出 bug 的那个值）。两条合起来
    /// 才把 23 这个**唯一正确值**钉死。
    ///
    /// **必须遍历字号缩放的整个区间**：列数是"当前字号算出来的"，所以"装得下"这条
    /// 不再是某一点的事实，而是对整个 `SCALE_MIN..=SCALE_MAX` 都成立。只测默认
    /// 字号的话，用户调大字号就会重演孤字行 —— 而那种 bug 只在"用户动过设置"后
    /// 出现，最难复现也最难归因。
    #[test]
    fn full_prewrapped_line_fits_the_real_font_width() {
        use crate::prefs::font::{SCALE_MAX, SCALE_MIN};
        let w = text_width();
        // 17 个采样点（含两端）：列数是台阶函数，两端 + 中间足够定位每级台阶；
        // 不必按 1% 的滑块粒度全扫，那只是把同一组台阶重复 85 遍。
        let mut worst_slack = f64::MAX;
        for i in 0..=16 {
            let scale = SCALE_MIN + (SCALE_MAX - SCALE_MIN) * (i as f64 / 16.0);
            let cols = columns_at(w, scale);
            let cjk_per_line = cols / 2;
            let advance = COMMENT_CJK_ADVANCE_AT_14 * scale;
            let line_w = cjk_per_line as f64 * advance;
            assert!(
                line_w <= w,
                "scale={scale:.3} 时预折出的满行 {cjk_per_line} 个全角字 = {line_w} DIP，\
                 超过正文宽 {w} DIP —— WinUI 会再折一次，行尾会多出一个孤字行\
                 （全角字宽按 {advance:.3} 标定）"
            );
            assert!(
                (cjk_per_line + 1) as f64 * advance > w,
                "scale={scale:.3} 时一行只排 {cjk_per_line} 个全角字就停了，而 {} 个能排下 \
                 —— 取值过于保守，每行右侧白浪费 {:.0} DIP",
                cjk_per_line + 1,
                (cjk_per_line + 1) as f64 * advance - w
            );
            worst_slack = worst_slack.min(w - line_w);
        }
        // 余量只做粗校验（> 0）；**量级**校验在
        // `guard_ratio_keeps_min_slack_well_above_subpixel_noise` 里，那条扫全区间
        // 并与无护栏对比（实测：无护栏 0.0047 DIP，有护栏 0.1193 DIP）。
        assert!(
            worst_slack > 0.0,
            "最小余量 {worst_slack:.4} DIP：某档字号的预折行宽等于或超过可用宽，\
             亚像素舍入就足以让 WinUI 提前折字。检查 COMMENT_WRAP_GUARD_RATIO"
        );
    }

    /// 护栏必须把**最小余量抬到一个远大于亚像素误差**的水平。
    ///
    /// 这条不能写成"无护栏时余量 ≤ 0"——实测不是：无护栏时全区间最小余量是
    /// **0.0047 DIP**（≈ 1/145 像素，精确到不是 0，但同样毫无意义）。所以真正要
    /// 断言的是**量级**：护栏必须把它抬高一个数量级以上。
    ///
    /// 为什么要较真这个数：`floor` 让行宽天然逼近可用宽，而 WinUI 在"行宽与可用宽
    /// 只差千分之几 DIP"时会不会提前折字，取决于字形 advance 的亚像素舍入 ——
    /// 这是**没法从代码判定、只能实测**的行为。留 0.0047 DIP 等于把成败押在舍入
    /// 方向上；留 ≥ 0.1 DIP 则两种舍入方向都安全。护栏就是这么定的。
    ///
    /// 顺带钉住"护栏不得改变默认字号的 46 列"（由 [`default_scale_yields_23_cjk_per_line`]
    /// 覆盖），避免有人为了加余量而牺牲默认档的排版密度。
    #[test]
    fn guard_ratio_keeps_min_slack_well_above_subpixel_noise() {
        let w = text_width();
        let span = SCALE_MAX - SCALE_MIN;
        let mut min_slack = f64::MAX;
        for i in 0..=1600 {
            let scale = SCALE_MIN + span * (i as f64 / 1600.0);
            let advance = COMMENT_CJK_ADVANCE_AT_14 * scale;
            let per_line = ((w - advance * COMMENT_WRAP_GUARD_RATIO) / advance).floor();
            min_slack = min_slack.min(w - per_line * advance);
        }
        assert!(
            min_slack >= 0.1,
            "最小余量 {min_slack:.4} DIP 太小，仍在亚像素舍入的量级里（护栏 \
             COMMENT_WRAP_GUARD_RATIO = {COMMENT_WRAP_GUARD_RATIO}）"
        );
    }

    /// 栏宽回落到 400 时列数就偏了 —— 这就是当初出 bug 的那一步。
    ///
    /// 钉住这个反例是为了让"两处口径脱钩"在测试里**可见**：任何人把右栏改小却
    /// 忘了改 `COMMENT_BODY_WIDTH`，这里会明确告诉他偏了多少列。
    #[test]
    fn narrower_panel_would_desync_columns() {
        let narrow = 400.0 - 12.0 * 2.0 - 16.0 - 12.0 * 2.0 - 36.0 - 10.0;
        let narrow_cols = columns_at(narrow, 1.0);
        let shift = columns_at(text_width(), 1.0).saturating_sub(narrow_cols);
        assert_ne!(
            narrow_cols,
            columns_at(text_width(), 1.0),
            "栏宽 400 推出的列数应与 440 不同 —— 这正是历史上预折行比真实边界晚 \
             {shift} 列的根因：栏宽改了、常量没跟着改"
        );
    }

    /// `action_bar` 的两行高度之和必须装得进信息区固定高度。
    ///
    /// 这是"简介被裁掉一半"那道故障的**唯一**防线。那道故障很安静：WinUI 的
    /// `Auto` 行按内容取高，两行加起来超出容器时**不报错、不告警**，只是底部
    /// 被裁 —— 用户看到的是"简介下面少了一截"，很容易被当成字号/行高问题去
    /// 查错地方。写死预算让改动简介高度 / UP 行行数时立刻在这里失败，而不是等
    /// 用户截图。
    ///
    /// **必须遍历整个字号缩放区间**：全局字号可调，而两行里含文字的部分都随字号变。
    /// 只验默认字号等于没验 —— 用户调小字号才是真出问题（**缩小侧**：需求随系数缩，
    /// 而纯间距的行间距/内边距不缩，整体缩放的预算掉得比需求快）。这不是假想：
    /// 第一版 `info_area_h()` 就是 `220 * scale`，`scale=0.75` 时预算 165 < 需求
    /// 174，**简介底部被裁掉 9 DIP**，就是这条测试当场抓出来的。
    #[test]
    fn info_area_fits_both_rows() {
        // 需求（两行内容的真实高）：含文字的两项随字号长，纯间距的两项不变。
        // 与 `info_area_h()` **完全同口径** —— 两条推导必须一致，否则预算与需求
        // 不是同一个模型，比出来的余量没有意义。
        let needed = |scale: f64| {
            UP_ROW_H_AT_1X * scale + INFO_ROW_SPACING + DESC_PADDING + desc_height_at(scale)
        };
        // 预算：`info_area_h()` 的逐项算法（纯函数化，便于跨 scale 求值）。
        let budget = |scale: f64| {
            UP_ROW_H_AT_1X * scale + desc_height_at(scale) + INFO_ROW_SPACING + DESC_PADDING
        };

        // 遍历**整个**缩放区间，不只是两端：两端能过不代表中间不过（列数/行高是
        // 台阶函数，缺口可能只出现在某一段）。17 个点足够覆盖每级台阶。
        for i in 0..=16 {
            let scale = SCALE_MIN
                + (SCALE_MAX - SCALE_MIN)
                    * (i as f64 / 16.0);
            let (n, b) = (needed(scale), budget(scale));
            assert!(
                n <= b,
                "scale={scale:.3} 时两行共需 {n} DIP（UP {} + 间距 {} + 简介内边距 {} \
                 + ScrollViewer {}），但信息区只有 {b} —— 简介底部会被静默裁掉 {} DIP。\
                 改 UP 行行数或简介高度时预算必须同步。",
                UP_ROW_H_AT_1X * scale,
                INFO_ROW_SPACING,
                DESC_PADDING,
                desc_height_at(scale),
                b - n
            );
        }

        // 纯函数化后的 `desc_area_height()`：与生产实现同口径。
        fn desc_height_at(scale: f64) -> f64 {
            DESC_AREA_HEIGHT_AT_1X * scale
        }

        // 顺带钉住：`INFO_AREA_H_AT_1X` 必须等于逐项之和。两者是**独立来源** ——
        // 一个是注释里那个"220"，一个是四项相加。改了任何一边而没改另一边，
        // 预算就会悄悄偏掉（之前正是这个不一致让缩小侧少了 9 DIP）。
        let sum = UP_ROW_H_AT_1X + INFO_ROW_SPACING + DESC_PADDING + DESC_AREA_HEIGHT_AT_1X;
        assert_eq!(
            INFO_AREA_H_AT_1X, sum,
            "INFO_AREA_H_AT_1X 必须等于逐项之和（UP + 间距 + 内边距 + 简介区）"
        );
    }

    #[test]
    fn ascii_and_cjk_count_differ_by_two() {
        let cols = comment_text_columns();
        // 正好等于列宽的 ASCII 文本不该被折行
        let ascii = "a".repeat(cols);
        assert_eq!(
            soft_wrap_column(&ascii, cols),
            ascii,
            "正好等于列宽的文本不该被折行"
        );
        // 同样长度的中文要折成两行：CJK 记 2 列。
        //
        // 每行的**字数**从列数推导（`cols / 2`）而不是写死 —— 之前写死 24，跟着
        // 列数从 48 改成 46 之后就对不上了。
        let cjk = "字".repeat(cols);
        let wrapped = soft_wrap_column(&cjk, cols);
        let per_line = cols / 2;
        assert_eq!(wrapped.lines().count(), 2, "中文记 2 列");
        assert_eq!(wrapped.lines().next().unwrap().chars().count(), per_line);
        assert_eq!(wrapped.lines().nth(1).unwrap().chars().count(), per_line);
    }

    /// 预折行与 WinUI 的 Wrap 各折一次会不会把行搞乱？
    ///
    /// `soft_wrap_column` 先按列宽插 `\n`，WinUI 再按**真实**宽 Wrap。两者的
    /// 口径只要有 1 列偏差，就可能出现"某行已经 47 列、真实宽 329 DIP 放不下
    /// 第 48 个字"→ WinUI 在预折点之前再折一次 → 那一行看起来莫名其妙地短。
    /// 留 1 列余量能吸收这点抖动。
    #[test]
    fn soft_wrap_never_exceeds_column_budget() {
        let budget = comment_text_columns();
        for s in ["a", "字", "a字", "字a", "  字  "] {
            for line in soft_wrap_column(s, budget).lines() {
                let cols: usize = line
                    .chars()
                    .map(|c| if c as u32 >= 0x2E80 { 2 } else { 1 })
                    .sum();
                assert!(cols <= budget, "{s:?} 折出了 {cols} 列的行，超出预算");
            }
        }
    }

    /// `fits_within` 是 `truncate_display_lines` 的零分配预检 —— 两者的判据必须
    /// **逐字等价**，否则预检会把"其实要截断"的判成不需要，长评论就不再折叠
    /// （可见回归）。本测试用穷举式输入矩阵把这条等价性钉死：只要
    /// `fits_within` 说"放得下"，`truncate_display_lines` 就必须返回 `None`；
    /// 反之必须返回 `Some`。
    #[test]
    fn fits_within_agrees_with_truncate_exactly() {
        let cases = [
            "", "a", "字", "a\nb", "\n", "\n\n", "a\n\nb", "\n\n\n\n",
            "aaaa", "字字", "a字b", "  a  ",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "字字字字字字字字字字字字字字字字字字字字字字字字字字字字字字",
            // 正好在阈值附近的几种（4 行 \n 与超列换行两条路径都要覆盖）
            "a\nb\nc\nd", "a\nb\nc\nd\ne", "a\nb\nc\nd\n\n\n",
            "a\nb\nc\nd\n\n\ne", "字字字字\n字字字字\n字字字字\n字字字字",
            "字字字字\n字字字字\n字字字字\n字字字字\n字字",
            // 尾随换行（不算截断）与"尾随换行后还有内容"（算截断）
            "a\nb\nc\nd\n", "a\nb\nc\nd\n\n", "a\nb\nc\nd\ne\n",
        ];
        // 多种 (列宽, 行数) 组合：列宽取小值才能让短输入也触到"超列"路径
        for &(cols, lines) in &[(1usize, 1usize), (2, 2), (4, 4), (8, 4), (3, 5), (20, 4)] {
            for s in cases {
                let fits = fits_within(s, cols, lines);
                let truncated = truncate_display_lines(s, cols, lines);
                assert_eq!(
                    fits,
                    truncated.is_none(),
                    "判据分叉：cols={cols} lines={lines} text={s:?} \
                     fits_within={fits} truncate={truncated:?}"
                );
            }
        }
    }

    /// 长评论折叠：4 行封顶，超出才给「查看更多」。
    #[test]
    fn truncate_only_when_over_four_lines() {
        let cols = comment_text_columns();
        let short = "短评论";
        assert_eq!(
            truncate_display_lines(short, cols, COMMENT_COLLAPSED_LINES),
            None,
            "放得下就不能截：否则会给一个点了没内容的「查看更多」"
        );
        // 正好 4 行
        let per_line = cols / 2;
        let exact = "字".repeat(per_line * COMMENT_COLLAPSED_LINES);
        assert_eq!(
            truncate_display_lines(&exact, cols, COMMENT_COLLAPSED_LINES),
            None,
            "正好 4 行属于放得下"
        );
        // 5 行 → 截到 4 行 + 省略号
        let long = "字".repeat(per_line * (COMMENT_COLLAPSED_LINES + 1));
        let short4 = truncate_display_lines(&long, cols, COMMENT_COLLAPSED_LINES)
            .expect("超长必须截断");
        assert!(short4.ends_with('…'));
        assert_eq!(short4.lines().count(), COMMENT_COLLAPSED_LINES);
    }

    /// 截断宽度口径必须与折行一致（CJK=2 / ASCII=1），否则点了「查看更多」
    /// 展开后还是同一个内容 = 用户以为按钮坏了。
    #[test]
    fn truncate_and_wrap_agree_on_width() {
        let cols = comment_text_columns();
        // 6 行 ASCII（必须 > 4 行才会触发截断；3 行那种会被上面那条"放得下就不截"覆盖）
        let long = "a".repeat(cols * 6);
        let short = truncate_display_lines(&long, cols, COMMENT_COLLAPSED_LINES).unwrap();
        for line in short.lines() {
            assert!(
                line.chars().count() <= cols,
                "截断后仍不得超列宽：{}",
                line.chars().count()
            );
        }
        // 展开后行数更多 → 确实有新内容（否则「查看更多」是假按钮）
        let full = soft_wrap_column(&long, cols);
        assert_eq!(full.lines().count(), 6);
        assert!(full.lines().count() > COMMENT_COLLAPSED_LINES);
    }

    /// 属地归一：接口自带「IP属地：」前缀，不能渲染成「IP 属地：IP属地：湖北」。
    #[test]
    fn location_prefix_stripped_and_blank_dropped() {
        assert_eq!(normalize_comment_location("IP属地：湖北"), Some("湖北"));
        assert_eq!(normalize_comment_location("IP属地:上海"), Some("上海"));
        assert_eq!(normalize_comment_location("IP 属地：北京"), Some("北京"));
        // 只剩前缀 = 没拿到属地 → 必须整段不出现，不能留光秃秃的「IP 属地：」
        assert_eq!(normalize_comment_location("IP属地："), None);
        assert_eq!(normalize_comment_location(""), None);
        assert_eq!(normalize_comment_location("   "), None);
        // 没有前缀的裸地名也认（B 站字段格式偶尔变化）
        assert_eq!(normalize_comment_location("广东"), Some("广东"));
    }

    /// 表情转义串必须从正文里剥掉，且要在折行**之前**。
    #[test]
    fn emote_tokens_stripped_from_body() {
        let emote = CommentEmote {
            token: "[doge]".to_string(),
            url: "http://x/e.png".to_string(),
            title: "滑稽".to_string(),
        };
        let emotes = vec![emote.clone()];
        assert_eq!(
            strip_emote_tokens("前[doge]后", &emotes).as_deref(),
            Some("前后"),
            "转义串必须被剥掉，否则正文里留着 [doge] 旁边又挂张图，像没渲染成功"
        );
        // 纯表情 → None（调用方据此跳过正文块，不留空行）
        assert_eq!(strip_emote_tokens("[doge]", &emotes), None);
        // 剥完不能留下多余空格
        assert_eq!(strip_emote_tokens("啊 [doge]", &emotes).as_deref(), Some("啊"));
        // 无表情时原样返回（不额外分配一次 trim）
        assert_eq!(strip_emote_tokens("普通评论", &[]).as_deref(), Some("普通评论"));
        // 互为前缀的 token：长的必须先删，否则短删完会留下半个 `[`
        let short_tok = CommentEmote {
            token: "[a]".to_string(),
            url: "u".to_string(),
            title: "t".to_string(),
        };
        let long_tok = CommentEmote {
            token: "[ab]".to_string(),
            url: "u".to_string(),
            title: "t".to_string(),
        };
        // 纯表情被剥干净 = `None`（不是 `Some("")`）——函数契约就是"空即 None"，
        // 调用方靠它跳过正文块。
        let pair = [short_tok, long_tok];
        assert_eq!(
            strip_emote_tokens("[ab]", &pair),
            None,
            "[a] 先删会把 [ab] 打成 b"
        );
        // 带正文时才验"没有残留半截 token"
        assert_eq!(
            strip_emote_tokens("x[ab]y", &pair).as_deref(),
            Some("xy"),
            "短的先删会在长 token 里留下乱码"
        );
    }

    /// 输入长度：空 / 超 1000 字都判不可发送，计数按**字符**不是字节。
    #[test]
    fn comment_length_guard() {
        assert!(!comment_len_ok(""), "空串不可发送");
        assert!(!comment_len_ok("   "), "纯空白不可发送");
        assert!(comment_len_ok("正常评论"));
        assert!(comment_len_ok(&"字".repeat(COMMENT_MAX_LEN)));
        assert!(!comment_len_ok(&"字".repeat(COMMENT_MAX_LEN + 1)));
        // 一个中文按 1 字（不是 3 字节）
        assert_eq!(comment_len_label(&"字".repeat(5)), "5/1000");
        // 超长要显式说超了多少
        let over = comment_len_label(&"字".repeat(COMMENT_MAX_LEN + 1));
        assert!(over.contains("超出"), "超长时文案要说明：{over}");
    }
}

#[cfg(test)]
mod replay_resume_tests {
    use super::{REPLAY_TAIL_SECS, PlayerState, replay_resume_target};

    /// ★ 回归：17 秒视频播完（`Stopped`、pos=17.11）后点播放，旧实现把结尾位置
    /// 当续播位传下去 → "从头播 0.38s 后啪跳到结尾"。真机日志见
    /// `replay_resume_target` 的文档。
    #[test]
    fn finished_playback_resumes_from_zero() {
        assert_eq!(
            replay_resume_target(PlayerState::Stopped, 17.0, 17.1),
            0.0,
            "播完后重播必须从头开始"
        );
    }

    /// **贴着结尾也归零**，即便内核还没报 Stopped：那种 seek 只会立刻再触发
    /// 一次 EOF，用户看到的是"点一下就结束"。
    #[test]
    fn near_tail_resumes_from_zero_even_when_not_stopped() {
        let d = 17.1;
        // 差 1.4s（在尾窗内）
        assert_eq!(replay_resume_target(PlayerState::Paused, 15.7, d), 0.0);
        // 差 0.1s
        assert_eq!(replay_resume_target(PlayerState::Paused, 17.0, d), 0.0);
        // 正好在边界外一点点 → 保留（不能把正常拖到结尾附近也抹掉）
        let just_outside = d - REPLAY_TAIL_SECS - 0.2;
        assert_eq!(
            replay_resume_target(PlayerState::Paused, just_outside, d),
            just_outside,
            "尾窗之外的位置必须原样保留，否则画质/分P 切换的续播会被吃掉"
        );
    }

    /// **时长未知（0）时不能用尾窗判据**：否则任何 pos >= -1.5 都归零，
    /// 正常的续播（时长还没拿到）会被误清。
    #[test]
    fn unknown_duration_keeps_position() {
        assert_eq!(replay_resume_target(PlayerState::Paused, 42.0, 0.0), 42.0);
    }

    /// **暂停在中间必须原样续播** —— 这是绝大多数情况，不能被这条规则误伤。
    #[test]
    fn mid_playback_pause_resumes_unchanged() {
        assert_eq!(replay_resume_target(PlayerState::Paused, 69.0, 2015.6), 69.0);
        assert_eq!(replay_resume_target(PlayerState::Playing, 12.5, 300.0), 12.5);
    }
}

#[cfg(test)]
mod stall_label_tests {
    use super::stall_label;
    use crate::window::player::policy::StreamSide;

    fn side(stalled: f64, cached: bool) -> StreamSide {
        StreamSide {
            window_bytes: 0,
            est_bps: 0.0,
            stalled_sec: stalled,
            in_flight: 0,
            whole_file_cached: cached,
        }
    }

    /// ★ 回归：`stalled_sec` 无界增长曾把排查带偏（2026-10-06）。音频整片下完
    /// 后字节永不增长 → 该值 1:1 跟墙钟涨（实测 astal 14→19→24→29→34→39），
    /// 而同期播放完全正常。展示层必须能把它和"真停滞"分开。
    #[test]
    fn whole_file_cached_shows_infinity_not_a_growing_number() {
        assert_eq!(stall_label(&side(9999.0, true)), "∞");
    }

    /// **没下完时照常显示秒数** —— 这个字段在"真的没在下"时仍有诊断价值，
    /// 不能为了修误导就把真信息一起抹掉。
    #[test]
    fn downloading_shows_seconds() {
        assert_eq!(stall_label(&side(12.0, false)), "12s");
        assert_eq!(stall_label(&side(0.0, false)), "0s");
    }

    /// ★ **必须穿过 `[policy]` 那一层格式化**（2026-10-06 审查抓出）。
    ///
    /// 上一版只测函数返回值，于是漏掉了真正的 bug：格式串写的是 `vstall={:.0}s`，
    /// 而 `format!` 的 `{:.N}` 对 `String` 是**按字符精度截断** —— 实测
    /// `format!("vstall={:.0}s", stall_label(..))` 恒等于 `"vstall=s"`，
    /// 秒数和新设计的 `∞` **双双消失**。只测返回值的单测给出的是虚假信心。
    ///
    /// 下面这个 `"vstall={}"` 必须与 `player.rs` 里 `[policy]` 那一行的
    /// **对应片段逐字一致**（单位 `s` 由 `stall_label` 自己带，格式串里
    /// **不能**再写一遍，否则会渲染成 `12ss`）。改格式串时本测试必须一起改。
    #[test]
    fn survives_the_policy_log_format_string() {
        for (side, want) in [
            (side(12.0, false), "vstall=12s"),
            (side(0.0, false), "vstall=0s"),
            (side(9999.0, true), "vstall=∞"),
            // 曾经出现过的真实形状：整片下完后无界增长
            (side(606.0, true), "vstall=∞"),
        ] {
            let rendered = format!("vstall={}", stall_label(&side));
            assert_eq!(rendered, want, "经格式串渲染后应保留完整内容");
        }
    }
}

/// 渲染一条评论所需的**只读状态快照**。
///
/// 为什么要有这个结构：`comment_item` 原来直接读 `&self` 上的五个字段，而
/// `ItemsRepeater` 的 `view_of` 闭包要求 `Fn(usize) -> View + 'static` —— 捕获
/// `&self` 会撞 "borrowed data escapes outside of method"。把这五个字段在**渲染
/// 入口处**拍成快照（`Arc` / `HashSet` / `HashMap` 都是 clone 即共享，代价极低），
/// `comment_item` 就退化成不借用 `self` 的普通函数，可以安全地进闭包。
///
/// 快照与真实状态的**一致性**：快照在 `comment_section` 每次渲染时重建，而
/// repeater 的 realize 发生在同一次布局里 → 看到的一定是当前帧的状态。
///
/// 定义放在文件末尾（所有 `impl` 之外）：它只是数据载体，不依赖任何方法。
#[derive(Clone)]
struct CommentRowState {
    /// 当前展开着回复框的目标 `(root, parent)`：只影响至多一条评论。
    reply_target: Option<(i64, i64, String)>,
    /// 正文已展开的评论（长评折叠）。
    expanded_comments: std::collections::HashSet<i64>,
    /// 回复草稿：本来就是 `Arc<Mutex<..>>`，clone 即共享，不需要深拷。
    reply_input: std::sync::Arc<std::sync::Mutex<String>>,
    /// 点赞的本地覆盖 `(liked, count)`。
    comment_like_overrides: std::collections::HashMap<i64, (bool, i64)>,
    /// 点赞请求进行中（按钮置灰防连点）。
    comment_like_inflight: std::collections::HashSet<i64>,
}
