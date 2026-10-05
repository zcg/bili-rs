//! 空降助手（SponsorBlock）：跳过赞助/广告/过场等片段
//!
//! 数据源：BilibiliSponsorBlock 社区服务器（bsbsb.top），API 由 bpi-rs
//! `sponsorblock` 客户端封装。设置持久化到数据目录。
//!
//! **默认关闭**（[`Settings::default`]）：启用这个功能 = 把"你在看哪个视频"持续
//! 发给第三方社区服务器；`track_stats` 还会上报跳过记录。隐私相关的开关一律
//! opt-in，由用户在设置页自己打开，且设置页把这件事写明了。
//!
//! 每类片段可配置动作：禁用 / 总是跳过 / 跳过一次 / 手动跳过（播放时显示按钮）。
//! 各类别默认动作对齐 PiliPlus：赞助/自我推广=总是跳过，其余=跳过一次，填充=禁用
//! （这份表只在用户已经把总开关打开之后才起作用）。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use bpi_rs::sponsorblock::SegmentItem;
use crate::api::Service;
use crate::core::storage::data_dir;
use std::collections::HashMap;
use std::fs::read_to_string;
use std::fs::write;
use std::thread::spawn;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

/// 片段动作
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SegmentAction {
    /// 禁用（不跳过也不显示）
    Disabled,
    /// 总是跳过
    AlwaysSkip,
    /// 跳过一次（本视频本次播放跳过一次）
    SkipOnce,
    /// 手动跳过（片段内显示跳过按钮）
    ManualButton,
}

/// 分类元数据：(API 类别名, 中文名, 默认动作)
pub const CATEGORIES: [(&str, &str, SegmentAction); 10] = [
    ("sponsor", "赞助/恰饭", SegmentAction::AlwaysSkip),
    ("selfpromo", "无偿/自我推广", SegmentAction::AlwaysSkip),
    ("exclusive_access", "独家访问/抢先体验", SegmentAction::SkipOnce),
    ("interaction", "三连/互动提醒", SegmentAction::SkipOnce),
    ("poi_highlight", "精彩时刻/重点", SegmentAction::SkipOnce),
    ("intro", "过场/开场动画", SegmentAction::SkipOnce),
    ("outro", "鸣谢/结束画面", SegmentAction::SkipOnce),
    ("preview", "回顾/概要", SegmentAction::SkipOnce),
    ("filler", "填充内容/前黑/后黑", SegmentAction::Disabled),
    ("music_offtopic", "音乐:非音乐部分", SegmentAction::Disabled),
];

/// 类别中文名
pub fn category_label(category: &str) -> &'static str {
    CATEGORIES
        .iter()
        .find(|(c, _, _)| *c == category)
        .map(|(_, l, _)| *l)
        .unwrap_or("其他")
}

/// 某类别的动作（设置快照里查；未配置用默认）
pub fn action_of(s: &Settings, category: &str) -> SegmentAction {
    s.actions
        .get(category)
        .copied()
        .unwrap_or_else(|| default_action(category))
}

fn default_action(category: &str) -> SegmentAction {
    CATEGORIES
        .iter()
        .find(|(c, _, _)| *c == category)
        .map(|(_, _, a)| *a)
        .unwrap_or(SegmentAction::SkipOnce)
}

/// 设置（持久化）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    /// 总开关
    pub enabled: bool,
    /// 忽略短于此时长的片段（秒）
    pub min_duration: f64,
    /// 显示跳过 Toast
    pub show_toast: bool,
    /// 跳过次数统计跟踪（向服务器上报 viewed）
    pub track_stats: bool,
    /// 用户 ID（首次随机生成）
    pub user_id: String,
    /// 各类别动作（缺省用默认表）
    pub actions: HashMap<String, SegmentAction>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            // 默认关闭：这是一个**会把你在看什么发给第三方**的功能。
            //
            // 打开它，播放器就会把当前视频的 BV 号 + 分 P 送到 BilibiliSponsorBlock
            // 社区服务器（bsbsb.top）去查片段；打开下面的"跳过统计上报"还会额外上报
            // 你跳过了哪一段。这类"默认替用户做主、自动外联"的行为不该由我们替他勾上
            // ——愿意用的用户自己开一次即可，设置页也把上报行为写明了。
            //
            // 注意：这不改变已存在的用户配置。`load()` 在文件缺失时才回落本默认值，
            // 老用户文件里存着 `enabled: true` 就还是开着（那是他当年选过的）。
            enabled: false,
            min_duration: 1.0,
            show_toast: true,
            // 上报开关同理默认关闭：它控制的是"把跳过记录发到社区服务器"，
            // 不是本地统计。本地统计在这个模块里并不存在。
            track_stats: false,
            user_id: String::new(),
            actions: HashMap::new(),
        }
    }
}

fn settings_path() -> PathBuf {
    data_dir().join("sponsorblock.json")
}

static SETTINGS: OnceLock<Mutex<Settings>> = OnceLock::new();
/// 运行时总开关镜像（播放器 500ms 轮询线程动态读，避免锁整个 Settings）。
///
/// 初值必须与 [`Settings::default`] 的 `enabled` 一致（关）：镜像在 `load()` 之前
/// 就是可读的，初值取 `true` 会让"启动到 load 之间"的任何一次读取都拿到"已启用"，
/// 于是默认关闭的承诺在这个窗口里被悄悄打破。
static ENABLED: AtomicBool = AtomicBool::new(false);

fn cell() -> &'static Mutex<Settings> {
    SETTINGS.get_or_init(|| Mutex::new(Settings::default()))
}

/// 启动时加载（main 调用）
pub fn load() {
    let mut s: Settings = read_to_string(settings_path())
        .ok()
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default();
    // 首次生成的匿名 ID **必须立即落盘**：本模块唯一的写盘点是 `save()`
    // （只由设置页触发），用户从不改设置时每次启动都会重新生成 → 上报的
    // 跳过统计被打散到无数个"新用户"上，等于没有统计。
    let generated_id = s.user_id.is_empty();
    if generated_id {
        // 随机生成 32 位十六进制用户 ID（官方格式；时间+地址熵混合）
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E3779B97F4A7C15)
            ^ (&s as *const _ as u64);
        s.user_id = (0..32)
            .map(|k| {
                // 简易 xorshift 派生
                let mut x = seed ^ (0x9E37_79B9_7F4A_7C15u64.wrapping_mul(k as u64 + 1));
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                format!("{:x}", (x >> 8) & 0xF)
            })
            .collect();
    }
    ENABLED.store(s.enabled, Ordering::Relaxed);
    *cell().lock().unwrap() = s;
    if generated_id {
        // 复用 save() 这条唯一写盘路径（含 ENABLED 同步与 cell 回写）。
        // 仅首次发生，多一次 clone 可忽略。
        save(snapshot());
    }
}

/// 当前设置快照（设置页渲染用）
pub fn snapshot() -> Settings {
    cell().lock().unwrap().clone()
}

/// 只读借用当前设置（**避免每 tick 克隆整个 `Settings`**）。
///
/// 播放器 500ms 轮询只要 `min_duration` / `show_toast` / `track_stats` 与
/// `actions` 表，而 [`snapshot`] 每次都把整个 `Settings` 复制一遍
/// （`HashMap<String, SegmentAction>` + `user_id` String ≈ 10 次堆分配/tick）。
/// 本函数让调用方在持锁状态下只读使用，零分配。
///
/// 闭包内**不得**调用本模块任何会再次加锁的函数（`snapshot` / `save` /
/// `load` —— 同锁重入即死锁）。锁序约定见 `window/player.rs` 轮询里的片段跳过段
/// （每 500ms 一次的那处）：settings → sb_segments → sb_skipped_once，无反向路径。
pub fn with_settings<R>(f: impl FnOnce(&Settings) -> R) -> R {
    let guard = cell().lock().unwrap();
    f(&guard)
}

/// 保存设置（设置页修改后调用；同步运行时镜像）
pub fn save(s: Settings) {
    ENABLED.store(s.enabled, Ordering::Relaxed);
    if let Ok(json) = serde_json::to_string_pretty(&s) {
        let _ = write(settings_path(), json);
    }
    *cell().lock().unwrap() = s;
}

/// 运行时总开关（轮询线程读）
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// 拉取视频片段（bvid + cid；cid None 时返回所有分 P）
pub fn fetch_segments(
    bvid: &str,
    cid: Option<u64>,
) -> Result<Vec<SegmentItem>, String> {
    let service = Service::get();
    service.block_on(async {
        let client = service
            .client()
            .sponsorblock()
            .with_origin("https://github.com/zcg-bili-rs")
            .with_ext_version("1.0.0");
        client
            .get_skip_segments(bvid, cid)
            .await
            .map_err(|e| e.to_string())
    })
}

/// 上报片段已跳过（统计跟踪：viewedVideoSponsorTime 记录一次跳过）
pub fn report_viewed(uuid: &str) {
    let uuid = uuid.to_string();
    let service = Service::get();
    spawn(move || {
        let _ = service.block_on(async {
            service
                .client()
                .sponsorblock()
                .viewed_video_sponsor_time(&uuid)
                .await
        });
    });
}
