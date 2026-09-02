//! UP 主空间视图（PiliPlus 同款布局 + Tab：投稿 / 合集 / 动态 [+ 私密 Tab]）。
//!
//! 两种挂载方式：
//! 1. 独立窗口（`open_up_window`，点击播放页 UP 主头像/名字时打开）
//! 2. 主窗口"我的"页内嵌（app.rs 顶层无条件调用 `up_space_view`，enabled 控制）
//!
//! ⚠️ reactor 的 hooks 槽位按组件内全局调用顺序索引——本函数的所有 hooks
//! 必须无条件声明（app.rs 嵌入时也必须每次渲染都调用本函数，enabled=false
//! 时 effects 空转、渲染返回空，绝不能按路由条件跳过调用）。
//!
//! 动态评论：视频动态 → 播放器评论区；图文/文字动态 → 独立评论窗口
//! （`open_dynamic_comments`，只读浏览 + 无限滚动）。

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use windows_reactor::*;

use crate::service::up::{UpCollection, UpDynamic, UpSpaceModel, UpVideoItem};

#[allow(non_snake_case)]
fn BILI_PINK() -> Color {
    crate::theme::accent()
}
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
const CARD_BG: Color = Color {
    a: 0,
    r: 0xF6,
    g: 0xF7,
    b: 0xFB,
};
const CARD_BORDER: Color = Color {
    a: 0x80,
    r: 0xFF,
    g: 0xFF,
    b: 0xFF,
};

thread_local! {
    static UP_WINDOW: RefCell<Option<WindowHandle>> = const { RefCell::new(None) };
    static DYN_CMT_WINDOW: RefCell<Option<WindowHandle>> = const { RefCell::new(None) };
}

/// 打开 UP 主空间独立窗口（mid == 自己 → 标题"我的空间"且不显示关注按钮）
pub fn open_up_window(mid: u64) {
    crate::diag(format!("[up_window] open_up_window mid={mid}"));
    UP_WINDOW.with(|slot| {
        if let Some(h) = slot.borrow().as_ref() {
            h.close();
        }
    });
    let is_self = crate::service::auth::my_mid_cached() == Some(mid);
    let saved = crate::cdn::backdrop_name();
    let mut window = ReactorWindow::new()
        .title(if is_self { "我的空间" } else { "UP 主空间" })
        .inner_size(1120.0, 720.0);
    match saved.as_str() {
        "mica_alt" => {
            window = window.backdrop(Backdrop::MicaAlt);
        }
        "acrylic" => {
            window = window.backdrop(Backdrop::Acrylic);
        }
        "none" => {}
        _ => {
            window = window.backdrop(Backdrop::Acrylic);
        }
    }
    match window.render(move |cx| up_space_view(cx, mid, Vec::new(), true, None)) {
        Ok(h) => UP_WINDOW.with(|slot| *slot.borrow_mut() = Some(h)),
        Err(e) => eprintln!("[up_window] 打开 UP 空间窗口失败: {e}"),
    }
}

/// UP 空间视图组件。`extra_tabs`：追加的私密 Tab（"我的"页传 历史记录/收藏/
/// 稍后再看），内容与数据由调用方管理。`enabled=false`：hooks 照常声明但
/// effects 空转、渲染返回空（app.rs 嵌入模式的路由开关）。
pub fn up_space_view(
    cx: &mut RenderCx,
    mid: u64,
    extra_tabs: Vec<(String, Element)>,
    enabled: bool,
    // 嵌入"我的"页时的退出登录按钮（独立窗口传 None）
    logout_slot: Option<Element>,
) -> Element {
    // ===================== hooks（固定序列，全部无条件） =====================
    let space = cx.use_ref(Arc::new(Mutex::new(None::<UpSpaceModel>)));
    let videos = cx.use_ref(Arc::new(Mutex::new(Vec::<UpVideoItem>::new())));
    let error = cx.use_ref(Arc::new(Mutex::new(None::<String>)));
    let page = cx.use_ref(Arc::new(Mutex::new(1u32)));
    let total = cx.use_ref(Arc::new(Mutex::new(0u64)));
    let is_end = cx.use_ref(Arc::new(AtomicBool::new(false)));
    let load_req = cx.use_state(1u32);
    // 无限滚动触底计数：on_view_changed 闭包只在首次挂载注册一次，捕获的
    // use_state 快照会让第二次 set 相同值不触发——用 Arc 原子计数动态取新值
    let more_req = cx.use_state(0u32);
    let more_seq = cx.use_ref(Arc::new(AtomicU64::new(0)));
    let (load_mutation, load_trigger) = cx.use_mutation::<()>();
    let (follow_mutation, follow_trigger) = cx.use_mutation::<()>();
    let follow_req = cx.use_state(0u32);
    let followed_override = cx.use_state(None::<bool>);
    // 投稿 hover 用 bvid（稳定标识）而非全局索引：索引随分页/排序切换/列表
    // 重排而漂移，按索引缓存的卡片回调会跟着失效（首页同款教训）。
    let hover = cx.use_state(None::<String>);
    // 投稿视频卡片事件回调缓存（key = bvid）。此前每次渲染都为每张卡新建三个
    // 闭包（数百张卡 = 数百次闭包分配 + 事件重挂），是 UP 空间滚动与 hover
    // 掉帧的主因之一。缓存后跨渲染复用同一 Arc（Callback PartialEq = Arc::ptr_eq）
    // → 未变化卡片命中 can_skip_update，跳过 diff 与事件重挂。
    let up_video_handlers = cx.use_ref(Arc::new(Mutex::new(
        std::collections::HashMap::<String, crate::ui::home::CardHandlers>::new(),
    )));
    // 投稿排序：0=最新发布 1=最多播放（PiliPlus 同款，右上角切换）
    let up_sort = cx.use_state(0u8);
    // Tab 状态：0=投稿 1=合集 2=动态 3+=extra_tabs
    let tab = cx.use_state(0u8);
    // Tab/合集展开的动态镜像：on_view_changed 只在首次挂载注册一次，
    // 捕获 use_state 快照会让切 Tab 后滚动仍走旧 Tab 分支（无限滚动失效）
    let tab_dyn = cx.use_ref(Arc::new(AtomicU8::new(0)));
    let coll_open_dyn = cx.use_ref(Arc::new(AtomicBool::new(false)));
    // 合集 Tab
    let collections = cx.use_ref(Arc::new(Mutex::new(None::<Vec<UpCollection>>)));
    let coll_loaded = cx.use_ref(Arc::new(AtomicBool::new(false)));
    let coll_req = cx.use_state(0u32);
    let coll_open = cx.use_state(None::<UpCollection>);
    let coll_videos = cx.use_ref(Arc::new(Mutex::new(Vec::<UpVideoItem>::new())));
    let coll_page = cx.use_ref(Arc::new(Mutex::new(1u32)));
    let coll_total = cx.use_ref(Arc::new(Mutex::new(0u64)));
    let coll_end = cx.use_ref(Arc::new(AtomicBool::new(false)));
    let coll_more_req = cx.use_state(0u32);
    let coll_more_seq = cx.use_ref(Arc::new(AtomicU64::new(0)));
    let (coll_mutation, coll_trigger) = cx.use_mutation::<()>();
    // 合集 hover 同样改稳定键（coll-{collection_id}），并缓存卡片回调。
    let coll_hover = cx.use_state(None::<String>);
    let up_coll_handlers = cx.use_ref(Arc::new(Mutex::new(
        std::collections::HashMap::<String, crate::ui::home::CardHandlers>::new(),
    )));
    // 投稿视频卡片回调：按 bvid 缓存复用（与首页 home_card_handlers 同源）。
    // clicked = 打开播放窗口；hover 写入 `hover` 稳定键。
    let video_handlers = {
        let cache = up_video_handlers.borrow().clone();
        let hover_set = hover.1.clone();
        move |bvid: &str| -> crate::ui::home::CardHandlers {
            let mut m = cache.lock().unwrap();
            // 死键清理：投稿列表随分页/排序切换不断累积 bvid，只增不减即泄漏。
            // 超阈值整体清空（最多重建一屏回调），代价远低于维护 LRU，也避免
            // 在渲染路径上反复收集活跃键集合（首页那套精细清理是必要的，因为
            // 首页卡片常驻）。
            if m.len() > 600 {
                m.clear();
            }
            if let Some(h) = m.get(bvid) {
                return h.clone();
            }
            let id = bvid.to_string();
            // 每个闭包各 clone 一份 bvid 再移入：直接移入 `id` 会让后续
            // `entered` 闭包无 `id` 可用（Fn 闭包不能把捕获值按值吃掉）。
            let id_tap = id.clone();
            let tapped = Callback::<()>::new(move |()| {
                crate::player_window::open_player_window(id_tap.clone())
            });
            let hset = hover_set.clone();
            let id_enter = id.clone();
            let entered = Callback::<PointerEventInfo>::new(move |_| {
                hset.call(Some(id_enter.clone()))
            });
            let hset = hover_set.clone();
            let exited = Callback::<()>::new(move |()| hset.call(None));
            let h = (tapped, entered, exited);
            m.insert(bvid.to_string(), h.clone());
            h
        }
    };
    // 合集卡片回调缓存（key = `coll-{id}`），以自由函数形式调用，避免闭包被
    // 推断成非 Fn 而在 FnMut 的 map 闭包里被按值移出（卡 940 编译错误）。
    let coll_cache = up_coll_handlers.borrow().clone();
    // 动态 Tab
    let dyn_items = cx.use_ref(Arc::new(Mutex::new(Vec::<UpDynamic>::new())));
    let dyn_offset = cx.use_ref(Arc::new(Mutex::new(None::<String>)));
    let dyn_has_more = cx.use_ref(Arc::new(AtomicBool::new(false)));
    let dyn_loaded = cx.use_ref(Arc::new(AtomicBool::new(false)));
    let dyn_more_req = cx.use_state(0u32);
    let dyn_more_seq = cx.use_ref(Arc::new(AtomicU64::new(0)));
    let (dyn_mutation, dyn_trigger) = cx.use_mutation::<()>();

    let inner_size = cx.use_inner_size();
    let cols = (((inner_size.width - 40.0) / 260.0).ceil() as usize).clamp(2, 4);
    let col_w = (inner_size.width - 40.0 - 16.0 * (cols as f64 - 1.0)) / cols as f64;
    let cover_h = col_w / 1.6;

    // ===================== effects =====================
    // 空间信息（load_req 递增触发重试）
    cx.use_effect((enabled, load_req.0), {
        let space = space.borrow().clone();
        let err = error.borrow().clone();
        let trig = load_trigger.clone();
        move || {
            if !enabled {
                return;
            }
            let space2 = space.clone();
            let err2 = err.clone();
            let trig2 = trig.clone();
            trig2.fire(move || match crate::service::up::up_space(mid) {
                Ok(s) => {
                    *space2.lock().unwrap() = Some(s);
                    Ok(())
                }
                Err(e) => {
                    *err2.lock().unwrap() = Some(e.clone());
                    Err(e)
                }
            });
        }
    });

    // 投稿第一页（排序切换 / 初始 / 重试）
    cx.use_effect((enabled, up_sort.0, load_req.0), {
        let videos = videos.borrow().clone();
        let page = page.borrow().clone();
        let total = total.borrow().clone();
        let is_end = is_end.borrow().clone();
        let err = error.borrow().clone();
        let order = up_sort.0;
        let trig = load_trigger.clone();
        move || {
            if !enabled {
                return;
            }
            let videos2 = videos.clone();
            let page2 = page.clone();
            let total2 = total.clone();
            let end2 = is_end.clone();
            let err2 = err.clone();
            let trig2 = trig.clone();
            trig2.fire(move || {
                *page2.lock().unwrap() = 1;
                match crate::service::up::up_videos_ordered(mid, 1, order) {
                    Ok(p) => {
                        let first_len = p.items.len();
                        *videos2.lock().unwrap() = p.items;
                        *total2.lock().unwrap() = p.total;
                        let done = first_len == 0 || first_len < 30;
                        end2.store(done, Ordering::Relaxed);
                        *err2.lock().unwrap() = None;
                        Ok(())
                    }
                    Err(e) => {
                        *err2.lock().unwrap() = Some(e.clone());
                        Err(e)
                    }
                }
            });
        }
    });

    // 投稿加载更多（滚到底；deps 含 up_sort——切排序时点击处理器已把
    // more_req 归零，此处守卫返回不会误拉旧排序页）
    cx.use_effect((enabled, more_req.0, up_sort.0), {
        let videos = videos.borrow().clone();
        let page = page.borrow().clone();
        let total = total.borrow().clone();
        let is_end = is_end.borrow().clone();
        let err = error.borrow().clone();
        let order = up_sort.0;
        let trig = load_trigger.clone();
        move || {
            if !enabled {
                return;
            }
            if more_req.0 == 0 || is_end.load(Ordering::Relaxed) {
                return;
            }
            let videos2 = videos.clone();
            let page2 = page.clone();
            let total2 = total.clone();
            let end2 = is_end.clone();
            let err2 = err.clone();
            let trig2 = trig.clone();
            trig2.fire(move || {
                let cur = *page2.lock().unwrap();
                match crate::service::up::up_videos_ordered(mid, cur + 1, order) {
                    Ok(p) => {
                        let got = p.items.len();
                        let mut list = videos2.lock().unwrap();
                        list.extend(p.items);
                        *page2.lock().unwrap() = cur + 1;
                        if p.total > 0 {
                            *total2.lock().unwrap() = p.total;
                        }
                        let done = got == 0
                            || (*total2.lock().unwrap() > 0
                                && list.len() as u64 >= *total2.lock().unwrap());
                        end2.store(done, Ordering::Relaxed);
                        *err2.lock().unwrap() = None;
                        Ok(())
                    }
                    Err(e) => {
                        *err2.lock().unwrap() = Some(e.clone());
                        Err(e)
                    }
                }
            });
        }
    });

    // 关注/取关
    cx.use_effect((enabled, follow_req.0), {
        let space = space.borrow().clone();
        let followed_now = followed_override.0;
        let trig = follow_trigger.clone();
        move || {
            if !enabled {
                return;
            }
            if follow_req.0 == 0 {
                return;
            }
            let Some(s) = space.lock().unwrap().clone() else {
                return;
            };
            let current = followed_now.unwrap_or(s.is_followed);
            let target = !current;
            let t = trig.clone();
            t.fire(move || crate::service::video::follow_up(mid, target));
        }
    });
    cx.use_effect((enabled, follow_mutation.clone()), {
        let followed_now = followed_override.0;
        let set_followed = followed_override.1.clone();
        let fm = follow_mutation.clone();
        move || {
            if !enabled {
                return;
            }
            if matches!(&fm, MutationState::Success(_)) {
                set_followed.call(Some(!followed_now.unwrap_or(false)));
            }
        }
    });

    // 合集列表：首次切到合集 Tab 时拉取
    cx.use_effect(
        (enabled, tab.0, coll_req.0),
        {
            let collections = collections.borrow().clone();
            let coll_loaded = coll_loaded.borrow().clone();
            let trig = coll_trigger.clone();
            move || {
                if !enabled {
                    return;
                }
                if tab.0 != 1 || coll_loaded.load(Ordering::Relaxed) {
                    return;
                }
                let cols2 = collections.clone();
                let loaded2 = coll_loaded.clone();
                let t = trig.clone();
                t.fire(move || match crate::service::up::up_collections(mid) {
                    Ok(list) => {
                        *cols2.lock().unwrap() = Some(list);
                        loaded2.store(true, Ordering::Relaxed);
                        Ok(())
                    }
                    Err(e) => Err(e),
                });
            }
        },
    );

    // 合集内视频第一页：打开某合集时重置并拉取
    cx.use_effect(
        (enabled, coll_open.0.clone()),
        {
            let coll_videos = coll_videos.borrow().clone();
            let coll_page = coll_page.borrow().clone();
            let coll_total = coll_total.borrow().clone();
            let coll_end = coll_end.borrow().clone();
            let coll_open_snap = coll_open.0.clone();
            let trig = coll_trigger.clone();
            move || {
                if !enabled {
                    return;
                }
                let Some(c) = coll_open_snap.clone() else {
                    return;
                };
                *coll_videos.lock().unwrap() = Vec::new();
                *coll_page.lock().unwrap() = 1;
                *coll_total.lock().unwrap() = 0;
                coll_end.store(false, Ordering::Relaxed);
                let vids2 = coll_videos.clone();
                let page2 = coll_page.clone();
                let total2 = coll_total.clone();
                let end2 = coll_end.clone();
                let t = trig.clone();
                t.fire(move || match crate::service::up::up_collection_videos(mid, &c, 1) {
                    Ok(p) => {
                        let first_len = p.items.len();
                        *vids2.lock().unwrap() = p.items;
                        *total2.lock().unwrap() = p.total;
                        *page2.lock().unwrap() = 1;
                        let done = first_len == 0 || first_len < 30;
                        end2.store(done, Ordering::Relaxed);
                        Ok(())
                    }
                    Err(e) => Err(e),
                });
            }
        },
    );

    // 合集内视频加载更多（滚到底）
    cx.use_effect((enabled, coll_more_req.0), {
        let coll_videos = coll_videos.borrow().clone();
        let coll_page = coll_page.borrow().clone();
        let coll_total = coll_total.borrow().clone();
        let coll_end = coll_end.borrow().clone();
        let coll_open_snap = coll_open.0.clone();
        let trig = coll_trigger.clone();
        move || {
            if !enabled {
                return;
            }
            if coll_more_req.0 == 0 || coll_end.load(Ordering::Relaxed) {
                return;
            }
            let Some(c) = coll_open_snap.clone() else {
                return;
            };
            let vids2 = coll_videos.clone();
            let page2 = coll_page.clone();
            let total2 = coll_total.clone();
            let end2 = coll_end.clone();
            let t = trig.clone();
            t.fire(move || {
                let cur = *page2.lock().unwrap();
                match crate::service::up::up_collection_videos(mid, &c, cur + 1) {
                    Ok(p) => {
                        let got = p.items.len();
                        let mut list = vids2.lock().unwrap();
                        list.extend(p.items);
                        *page2.lock().unwrap() = cur + 1;
                        if p.total > 0 {
                            *total2.lock().unwrap() = p.total;
                        }
                        let done = got == 0
                            || (*total2.lock().unwrap() > 0
                                && list.len() as u64 >= *total2.lock().unwrap());
                        end2.store(done, Ordering::Relaxed);
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            });
        }
    });

    // 动态：切到动态 Tab 拉第一页；滚到底拉下一页（游标 offset）
    cx.use_effect(
        (enabled, tab.0, dyn_more_req.0),
        {
            let dyn_items = dyn_items.borrow().clone();
            let dyn_offset = dyn_offset.borrow().clone();
            let dyn_has_more = dyn_has_more.borrow().clone();
            let dyn_loaded = dyn_loaded.borrow().clone();
            let trig = dyn_trigger.clone();
            move || {
                if !enabled {
                    return;
                }
                if tab.0 != 2 {
                    return;
                }
                let first = !dyn_loaded.load(Ordering::Relaxed);
                if !first && !dyn_has_more.load(Ordering::Relaxed) {
                    return;
                }
                if !first && dyn_more_req.0 == 0 {
                    return;
                }
                let offset = if first {
                    None
                } else {
                    dyn_offset.lock().unwrap().clone()
                };
                let items2 = dyn_items.clone();
                let offset2 = dyn_offset.clone();
                let more2 = dyn_has_more.clone();
                let loaded2 = dyn_loaded.clone();
                let t = trig.clone();
                t.fire(move || match crate::service::up::up_dynamics(mid, offset) {
                    Ok((items, next, has_more)) => {
                        let mut list = items2.lock().unwrap();
                        let known: std::collections::HashSet<String> =
                            list.iter().map(|d| d.id.clone()).collect();
                        list.extend(items.into_iter().filter(|d| !known.contains(&d.id)));
                        *offset2.lock().unwrap() = next;
                        more2.store(has_more, Ordering::Relaxed);
                        loaded2.store(true, Ordering::Relaxed);
                        Ok(())
                    }
                    Err(e) => Err(e),
                });
            }
        },
    );

    // ===================== 渲染 =====================
    // 嵌入模式：非"我的"页时渲染空（hooks 已无条件声明，槽位稳定不闪退）
    if !enabled {
        return Element::Empty;
    }
    // 同步动态镜像（滚动 handler 每帧动态读）
    tab_dyn.borrow().store(tab.0, Ordering::Relaxed);
    coll_open_dyn
        .borrow()
        .store(coll_open.0.is_some(), Ordering::Relaxed);
    // 渲染数据一律**持锁借用**：UP 空间页含投稿（上限 90）、合集视频、动态
    // 等多条列表，旧实现每次重渲染把每条列表连同全部 String 深拷贝一遍
    //（hover / 滚动 / 加载信号都会高频触发重渲染），克隆结果只用于本次构建
    // Element。guard 存活到渲染函数结束，使用点全是只读借用。
    // 安全性：渲染期间无其他路径持这些锁反向等待（后台 fetch 只写不读其他锁，
    // 滚动回调在渲染函数之外执行）；后台线程写回时会被锁短暂阻塞几 ms。
    let space_ref = space.borrow();
    let space_guard = space_ref.lock().unwrap();
    let space_data = space_guard.as_ref();
    let videos_ref = videos.borrow();
    let videos_data = videos_ref.lock().unwrap();
    let total_val = *total.borrow().lock().unwrap();
    let is_end_val = is_end.borrow().load(Ordering::Relaxed);
    let err_ref = error.borrow();
    let err = err_ref.lock().unwrap();
    let loading = matches!(&load_mutation, MutationState::Loading);
    let is_self = crate::service::auth::my_mid_cached() == Some(mid);
    let logged_in = crate::service::auth::is_logged_in();
    let followed_now = followed_override
        .0
        .unwrap_or_else(|| space_data.map(|s| s.is_followed).unwrap_or(false));
    let follow_loading = matches!(&follow_mutation, MutationState::Loading);
    let coll_ref = collections.borrow();
    let coll_guard = coll_ref.lock().unwrap();
    let coll_data = coll_guard.as_ref();
    let coll_loading = matches!(&coll_mutation, MutationState::Loading);
    let coll_open_item = coll_open.0.clone();
    let coll_videos_ref = coll_videos.borrow();
    let coll_videos_data = coll_videos_ref.lock().unwrap();
    let coll_total_val = *coll_total.borrow().lock().unwrap();
    let coll_end_val = coll_end.borrow().load(Ordering::Relaxed);
    let dyn_ref = dyn_items.borrow();
    let dyn_data = dyn_ref.lock().unwrap();
    let dyn_loading = matches!(&dyn_mutation, MutationState::Loading);
    let dyn_has_more_val = dyn_has_more.borrow().load(Ordering::Relaxed);
    let dyn_loaded_val = dyn_loaded.borrow().load(Ordering::Relaxed);

    let _on_close = move || {
        UP_WINDOW.with(|slot| {
            if let Some(h) = slot.borrow().as_ref() {
                h.close();
            }
        });
    };

    // ===== 头部：资料 + Tab（固定，不随内容滚动）=====
    // 空间背景图（top_photo）已移除：用户要求不需要背景图，内容上提
    let profile_row: Element = match space_data.as_ref() {
        Some(s) => {
            let avatar: Element = if s.face.is_empty() {
                border(Element::Empty)
                    .width(72.0)
                    .height(72.0)
                    .background(Color {
                        a: 120,
                        r: 0xA2,
                        g: 0xA7,
                        b: 0xB0,
                    })
                    .corner_radius(36.0)
                    .into()
            } else {
                border(
                    Image::new_with_uri(&s.face)
                        .decode_width(144)
                        .stretch(Stretch::UniformToFill)
                        .width(72.0)
                        .height(72.0),
                )
                .corner_radius(36.0)
                .into()
            };
            let identity = vstack((
                hstack((
                    text_block(&s.name)
                        .font_size(20.0)
                        .bold()
                        .foreground(TEXT_PRIMARY),
                    text_block(format!("Lv.{}", s.level))
                        .font_size(12.0)
                        .foreground(BILI_PINK())
                        .vertical_alignment(VerticalAlignment::Bottom),
                ))
                .spacing(8.0),
                caption(format!("UID: {}", s.mid)).foreground(TEXT_SECONDARY),
                text_block(if s.sign.is_empty() {
                    "这位 UP 主很神秘…"
                } else {
                    &s.sign
                })
                .font_size(13.0)
                .foreground(TEXT_SECONDARY)
                .wrap()
                .max_lines(2)
                .text_trimming(TextTrimming::CharacterEllipsis),
            ))
            .spacing(6.0)
            .horizontal_alignment(HorizontalAlignment::Stretch);
            let stat = |num: u64, label: &str| -> Element {
                vstack((
                    text_block(crate::model::fmt_count(num))
                        .font_size(16.0)
                        .bold()
                        .foreground(TEXT_PRIMARY)
                        .horizontal_alignment(HorizontalAlignment::Center),
                    caption(label).foreground(TEXT_SECONDARY),
                ))
                .spacing(2.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .into()
            };
            let right: Element = if is_self {
                border(caption(if logged_in { "这是你本人" } else { "" }).foreground(TEXT_SECONDARY))
                    .vertical_alignment(VerticalAlignment::Center)
                    .into()
            } else {
                let label = if follow_loading {
                    "…".to_string()
                } else if followed_now {
                    "已关注".to_string()
                } else {
                    "+ 关注".to_string()
                };
                let mut btn = button(label)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .vertical_alignment(VerticalAlignment::Bottom)
                    .enabled(logged_in && !follow_loading);
                if followed_now {
                    btn = btn.subtle();
                } else {
                    btn = btn.background(BILI_PINK()).foreground(Color {
                        a: 255,
                        r: 0xFF,
                        g: 0xFF,
                        b: 0xFF,
                    });
                }
                btn.on_click({
                    let set_req = follow_req.1.clone();
                    move || set_req.call(follow_req.0 + 1)
                })
                .into()
            };
            let right_col: Element = vstack((
                hstack((stat(s.follower, "粉丝"), stat(s.following, "关注")))
                    .spacing(28.0)
                    .horizontal_alignment(HorizontalAlignment::Center),
                if is_self {
                    // 自己的空间：退出登录按钮（嵌入"我的"页时由调用方传入）
                    logout_slot.unwrap_or(Element::Empty)
                } else {
                    right
                },
            ))
            .spacing(10.0)
            .into();
            grid((
                border(avatar).grid_column(0),
                identity.grid_column(1),
                border(right_col).grid_column(2),
            ))
            .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
            .column_spacing(14.0)
            .into()
        }
        None => caption("正在加载 UP 主信息…").foreground(TEXT_SECONDARY).into(),
    };

    // ===== Tab 栏：下划线风格（PiliPlus 同款），均分宽度 =====
    let tab_chip = |label: String, idx: u8, selected: bool| -> Element {
        let col: Element = vstack((
            text_block(label)
                .font_size(14.0)
                .foreground(if selected { BILI_PINK() } else { TEXT_SECONDARY })
                .horizontal_alignment(HorizontalAlignment::Center),
            border(Element::Empty)
                .height(2.0)
                .corner_radius(1.0)
                .width(36.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .background(if selected {
                    BILI_PINK()
                } else {
                    Color {
                        a: 0,
                        r: 0,
                        g: 0,
                        b: 0,
                    }
                }),
        ))
        .spacing(4.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .into();
        border(col)
            .vertical_alignment(VerticalAlignment::Stretch)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .on_tapped({
                let set_tab = tab.1.clone();
                move || set_tab.call(idx)
            })
            .into()
    };
    let mut tab_chips: Vec<Element> = vec![
        tab_chip("投稿".to_string(), 0, tab.0 == 0),
        tab_chip("合集".to_string(), 1, tab.0 == 1),
        tab_chip("动态".to_string(), 2, tab.0 == 2),
    ];
    for (i, (label, _)) in extra_tabs.iter().enumerate() {
        tab_chips.push(tab_chip(label.clone(), (3 + i) as u8, tab.0 == (3 + i) as u8));
    }
    let n_tabs = tab_chips.len();
    let placed_tabs: Vec<Element> = tab_chips
        .drain(..)
        .enumerate()
        .map(|(i, el)| {
            border(el)
                .grid_column(i as i32)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into()
        })
        .collect();
    let tab_bar: Element = grid(placed_tabs)
        .columns(std::iter::repeat_n(GridLength::STAR, n_tabs))
        .into();

    // ===== Tab 内容 =====
    // —— 投稿 ——
    let uploads_body: Element = if loading && videos_data.is_empty() {
        center_hint(ProgressRing::indeterminate().width(40.0).height(40.0).into())
    } else if let Some(e) = err.as_ref() {
        error_box(e, {
            let set = load_req.1.clone();
            move || set.call(load_req.0 + 1)
        })
    } else if videos_data.is_empty() {
        center_hint(caption("TA 还没有投稿视频").foreground(TEXT_SECONDARY).into())
    } else {
        let sort_chip = |label: &str, idx: u8| -> Element {
            border(
                text_block(label)
                    .font_size(12.5)
                    .foreground(if up_sort.0 == idx { BILI_PINK() } else { TEXT_SECONDARY }),
            )
            .padding(Thickness {
                left: 8.0,
                top: 4.0,
                right: 8.0,
                bottom: 4.0,
            })
            .corner_radius(6.0)
            .background(if up_sort.0 == idx {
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
            .on_tapped({
                let set_sort = up_sort.1.clone();
                let videos_reset = videos.borrow().clone();
                let page_reset = page.borrow().clone();
                let total_reset = total.borrow().clone();
                let end_reset = is_end.borrow().clone();
                let set_more = more_req.1.clone();
                move || {
                    if up_sort.0 == idx {
                        return;
                    }
                    *videos_reset.lock().unwrap() = Vec::new();
                    *page_reset.lock().unwrap() = 1;
                    *total_reset.lock().unwrap() = 0;
                    end_reset.store(false, Ordering::Relaxed);
                    set_more.call(0);
                    set_sort.call(idx);
                }
            })
            .into()
        };
        let section: Element = grid((
            text_block(if total_val > 0 {
                format!("共{}视频", crate::model::fmt_count(total_val))
            } else {
                "投稿".to_string()
            })
            .font_size(15.0)
            .bold()
            .foreground(TEXT_PRIMARY)
            .vertical_alignment(VerticalAlignment::Center)
            .grid_column(0),
            hstack((sort_chip("最新发布", 0), sort_chip("最多播放", 1)))
                .spacing(6.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .grid_column(1),
        ))
        .columns([GridLength::STAR, GridLength::Auto])
        .into();
        let cards: Vec<Element> = videos_data
            .iter()
            .map(|v| {
                up_video_card(
                    v,
                    cover_h,
                    hover.0.as_deref() == Some(v.bvid.as_str()),
                    video_handlers(&v.bvid),
                )
            })
            .collect();
        let grid_el = card_grid(cards, cols);
        let footer = load_footer(loading, is_end_val);
        vstack((section, grid_el, footer))
            .spacing(14.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into()
    };

    // —— 合集 ——
    let collections_body: Element = if let Some(opened) = &coll_open_item {
        let back = border(
            text_block("‹ 返回合集列表")
                .font_size(13.0)
                .foreground(TEXT_PRIMARY),
        )
        .background(CARD_BG)
        .border_brush(CARD_BORDER)
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(6.0)
        .padding(Thickness {
            left: 10.0,
            top: 6.0,
            right: 10.0,
            bottom: 6.0,
        })
        .on_tapped({
            let set_open = coll_open.1.clone();
            move || set_open.call(None)
        });
        let title: Element = hstack((
            back,
            text_block(format!(
                "{} · {} 个视频",
                opened.name,
                crate::model::fmt_count(coll_total_val.max(opened.total))
            ))
            .font_size(16.0)
            .bold()
            .foreground(TEXT_PRIMARY),
        ))
        .spacing(12.0)
        .into();
        let body: Element = if coll_loading && coll_videos_data.is_empty() {
            center_hint(ProgressRing::indeterminate().width(40.0).height(40.0).into())
        } else if coll_videos_data.is_empty() {
            center_hint(caption("合集中暂无视频").foreground(TEXT_SECONDARY).into())
        } else {
            let cards: Vec<Element> = coll_videos_data
                .iter()
                .map(|v| {
                    up_video_card(
                        v,
                        cover_h,
                        coll_hover.0.as_deref() == Some(v.bvid.as_str()),
                        video_handlers(&v.bvid),
                    )
                })
                .collect();
            let grid_el = card_grid(cards, cols);
            let footer = load_footer(coll_loading, coll_end_val);
            vstack((grid_el, footer))
                .spacing(14.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into()
        };
        vstack((title, body))
            .spacing(14.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into()
    } else if let Some(list) = coll_data.as_ref() {
        if list.is_empty() {
            center_hint(caption("TA 还没有创建合集").foreground(TEXT_SECONDARY).into())
        } else {
            let cards: Vec<Element> = list
                .iter()
                .map(|c| {
                    collection_card(
                        c,
                        cover_h,
                        coll_hover.0.as_deref() == Some(&format!("coll-{}", c.id)),
                        // 直接把 setter（SetState）传进自由函数，由它按 key 缓存
                        // 逐卡 Callback；这里每次渲染多构造两个 setter clone，开销
                        // 可忽略（真正的重活是逐卡 Callback 构建，已在缓存里）。
                        coll_card_handlers(&coll_cache, coll_open.1.clone(), coll_hover.1.clone(), c),
                    )
                })
                .collect();
            let grid_el = card_grid(cards, cols);
            vstack((grid_el,))
                .spacing(14.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into()
        }
    } else if coll_loading {
        center_hint(ProgressRing::indeterminate().width(40.0).height(40.0).into())
    } else {
        center_hint(caption("上滑加载合集…").foreground(TEXT_SECONDARY).into())
    };

    // —— 动态（PiliPlus 同款多列网格）——
    let dynamics_body: Element = if !dyn_loaded_val && dyn_loading {
        center_hint(ProgressRing::indeterminate().width(40.0).height(40.0).into())
    } else if dyn_data.is_empty() {
        center_hint(
            caption(if dyn_loaded_val {
                "TA 还没有发布动态"
            } else {
                "上滑加载动态…"
            })
            .foreground(TEXT_SECONDARY)
            .into(),
        )
    } else {
        let mut cards: Vec<Element> = dyn_data
            .iter()
            .map(|d| dynamic_card(d, cover_h))
            .collect();
        cards.push(load_footer(dyn_loading, !dyn_has_more_val && dyn_loaded_val));
        card_grid(cards, cols)
    };

    let tab_content: Element = match tab.0 {
        1 => collections_body,
        2 => dynamics_body,
        n if n >= 3 => extra_tabs
            .get((n - 3) as usize)
            .map(|(_, el)| el.clone())
            .unwrap_or(Element::Empty),
        _ => uploads_body,
    };

    // ===== 根布局：头部固定（Auto 行）+ 内容区滚动（STAR 行）=====
    let divider: Element = border(Element::Empty)
        .height(1.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .background(Color {
            a: 28,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        })
        .into();
    let head_inner: Element = vstack((profile_row, divider, tab_bar))
        .spacing(14.0)
        .padding(Thickness {
            left: 20.0,
            top: 14.0,
            right: 20.0,
            bottom: 14.0,
        })
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .into();
    let header: Element = vstack((head_inner,))
        .spacing(0.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .into();
    let list_content: Element = vstack((tab_content,))
        .padding(Thickness {
            left: 20.0,
            top: 0.0,
            right: 20.0,
            bottom: 20.0,
        })
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .into();

    // 无限滚动：滚到底（提前 450px）→ 按 Tab 触发对应加载
    // ⚠️ on_view_changed 闭包只在首次挂载注册一次：计数/标记全部 Arc 动态读
    let scroller =
        scroll_viewer(list_content).vertical_scroll_bar_visibility(ScrollBarVisibility::Visible);
    let scroller = {
        let set_more = more_req.1.clone();
        let more_seq_a = more_seq.borrow().clone();
        let end = is_end.borrow().clone();
        let set_coll_more = coll_more_req.1.clone();
        let coll_more_seq_a = coll_more_seq.borrow().clone();
        let coll_end = coll_end.borrow().clone();
        let coll_open_dyn_a = coll_open_dyn.borrow().clone();
        let set_dyn_more = dyn_more_req.1.clone();
        let dyn_more_seq_a = dyn_more_seq.borrow().clone();
        let dyn_has_more = dyn_has_more.borrow().clone();
        // ⚠️ on_view_changed 只在首次挂载注册：tab 用 Arc 镜像动态读，
        // 快照会让切 Tab 后滚动仍走旧 Tab 分支（无限滚动失效根因）
        let tab_dyn_a = tab_dyn.borrow().clone();
        scroller.on_view_changed(move |offset, scrollable| {
            if scrollable <= 0.0 || offset + 450.0 < scrollable {
                return;
            }
            match tab_dyn_a.load(Ordering::Relaxed) {
                0 => {
                    if !end.load(Ordering::Relaxed) {
                        set_more.call(more_seq_a.fetch_add(1, Ordering::Relaxed) as u32 + 1);
                    }
                }
                1 => {
                    if coll_open_dyn_a.load(Ordering::Relaxed)
                        && !coll_end.load(Ordering::Relaxed)
                    {
                        set_coll_more
                            .call(coll_more_seq_a.fetch_add(1, Ordering::Relaxed) as u32 + 1);
                    }
                }
                _ => {
                    if dyn_has_more.load(Ordering::Relaxed) {
                        set_dyn_more
                            .call(dyn_more_seq_a.fetch_add(1, Ordering::Relaxed) as u32 + 1);
                    }
                }
            }
        })
    };
    grid((
        border(header).grid_row(0).grid_column(0),
        border(scroller).grid_row(1).grid_column(0),
    ))
    .rows([GridLength::Auto, GridLength::STAR])
    .columns([GridLength::STAR])
    .into()
}

// ===================== 小组件 =====================

/// 居中提示容器（加载/空态）
fn center_hint(inner: Element) -> Element {
    vstack((inner,))
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into()
}

/// 错误框（错误信息 + 重试）
fn error_box(e: &str, on_retry: impl Fn() + 'static) -> Element {
    vstack((
        text_block("加载失败").font_size(18.0).bold(),
        text_block(e).foreground(TEXT_SECONDARY).wrap(),
        button("重试").on_click(on_retry),
    ))
    .spacing(12.0)
    .horizontal_alignment(HorizontalAlignment::Center)
    .vertical_alignment(VerticalAlignment::Center)
    .into()
}

/// 卡片网格：按 cols 列排布（显式 grid_row/grid_column，防全部重叠）
fn card_grid(cards: Vec<Element>, cols: usize) -> Element {
    let rows = cards.len().div_ceil(cols);
    let children: Vec<Element> = cards
        .into_iter()
        .enumerate()
        .map(|(i, card)| {
            border(card)
                .grid_row((i / cols) as i32)
                .grid_column((i % cols) as i32)
                .into()
        })
        .collect();
    grid(children)
        .columns(std::iter::repeat_n(GridLength::STAR, cols))
        .rows(std::iter::repeat_n(GridLength::Auto, rows.max(1)))
        .column_spacing(16.0)
        .row_spacing(16.0)
        .into()
}

/// 列表底部状态行（加载中 / 已到底；保持存在防布局跳变）
fn load_footer(loading: bool, is_end: bool) -> Element {
    let inner: Element = if loading {
        hstack((
            ProgressRing::indeterminate().width(12.0).height(12.0),
            caption("加载中…").foreground(TEXT_SECONDARY),
        ))
        .spacing(6.0)
        .into()
    } else if is_end {
        caption("· 已到底 ·").foreground(TEXT_SECONDARY).into()
    } else {
        caption("下滑自动加载").foreground(TEXT_SECONDARY).into()
    };
    border(inner)
        .horizontal_alignment(HorizontalAlignment::Center)
        .padding(4.0)
        .into()
}

/// 合集卡片：封面 16:10 + 名称（2行截断）+ 视频数；点击进入合集
/// 合集/系列卡片（📁 + 标题 + 数量；点击展开该合集视频列表）。
///
/// 同 `up_video_card`：事件回调由调用方按 `coll-{id}` 缓存为稳定 `Callback`，
/// 并 `.with_key` 按集合 id 复用 native 控件（hover 高亮靠 `hovered` 参数，
/// 该参数是调用方用稳定键比较得出的 bool，不依赖列表位置）。
/// 合集卡片回调构造（自由函数版，避免闭包在 FnMut map 中被按值移出）。
/// 按 `coll-{id}` 缓存：首次遇到某合集时构建四个稳定 `Callback`（tapped 展开
/// 该合集、enter/exit 写 `coll_hover` 稳定键），之后复用同一 Arc（Callback 的
/// PartialEq = Arc::ptr_eq）→ 未变化的合集卡命中 `can_skip_update`。`cache` 是
/// `Arc<Mutex<HashMap>>`，`open_set`/`hover_set` 是两个 hook setter（已 Clone，
/// 各自被移入对应 `Callback`）。
fn coll_card_handlers(
    cache: &Arc<Mutex<std::collections::HashMap<String, crate::ui::home::CardHandlers>>>,
    // 直接收 `SetState` setter（它有固有的 `.call` 方法，稳定可用）；不要用
    // 通用 `impl Fn` 参数——`SetState` 不实现 `Fn` trait，写 `impl Fn` 会拒收。
    open_set: windows_reactor::SetState<Option<UpCollection>>,
    hover_set: windows_reactor::SetState<Option<String>>,
    c: &UpCollection,
) -> crate::ui::home::CardHandlers {
    let mut m = cache.lock().unwrap();
    if m.len() > 300 {
        m.clear();
    }
    let key = format!("coll-{}", c.id);
    if let Some(h) = m.get(&key) {
        return h.clone();
    }
    let cobj = c.clone();
    // 每张合集卡各 clone 一份 UpCollection 供 tapped 打开（Callback 是 Fn，必须
    // clone 而非把捕获值按值移入，否则退化为 FnOnce 无法被 reconciler 复用）。
    let tapped = Callback::<()>::new(move |()| open_set.call(Some(cobj.clone())));
    let hset = hover_set.clone();
    let entered_key = key.clone();
    let entered = Callback::<PointerEventInfo>::new(move |_| hset.call(Some(entered_key.clone())));
    let hset = hover_set.clone();
    let exited = Callback::<()>::new(move |()| hset.call(None));
    let h = (tapped, entered, exited);
    m.insert(key, h.clone());
    h
}

fn collection_card(
    c: &UpCollection,
    cover_h: f64,
    hovered: bool,
    handlers: crate::ui::home::CardHandlers,
) -> Element {
    let cover_uri = crate::img_cache::display_uri(&c.cover);
    let cover: Element = grid((
        border(Element::Empty)
            .background(Color {
                a: 255,
                r: 0x1F,
                g: 0x1F,
                b: 0x24,
            })
            .height(cover_h)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        Image::new_with_uri(cover_uri)
            .decode_width(320)
            .stretch(Stretch::UniformToFill)
            .height(cover_h)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        border(
            caption(format!("{} 个", crate::model::fmt_count(c.total)))
                .foreground(Color {
                    a: 255,
                    r: 0xFF,
                    g: 0xFF,
                    b: 0xFF,
                }),
        )
        .background(Color {
            a: 150,
            r: 0,
            g: 0,
            b: 0,
        })
        .corner_radius(4.0)
        .padding(Thickness {
            left: 6.0,
            top: 3.0,
            right: 6.0,
            bottom: 3.0,
        })
        .margin(6.0)
        .horizontal_alignment(HorizontalAlignment::Right)
        .vertical_alignment(VerticalAlignment::Bottom),
    ))
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into();
    border(
        vstack((
            border(cover).corner_radius(8.0),
            text_block(&c.name)
                .font_size(14.0)
                .bold()
                .wrap()
                .max_lines(2)
                .text_trimming(TextTrimming::CharacterEllipsis)
                .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY }),
            caption(format!(
                "{} · {}个视频",
                if c.is_season { "合集" } else { "系列" },
                crate::model::fmt_count(c.total)
            ))
            .foreground(TEXT_SECONDARY),
        ))
        .spacing(8.0)
        .padding(12.0),
    )
    .corner_radius(10.0)
    .background(CARD_BG)
    .border_brush(if hovered { BILI_PINK() } else { CARD_BORDER })
    .border_thickness(Thickness::uniform(1.0))
    .on_tapped(handlers.0)
    .on_pointer_entered(handlers.1)
    .on_pointer_exited(handlers.2)
    .with_key(format!("coll-{}", c.id))
    .into()
}

/// 动态卡片（PiliPlus 同款网格卡片）：头部（头像+昵称+时间·动作）→ 大封面
/// （时长/播放/弹幕叠加）→ 正文 → 配图 → 转发摘要 → 操作行（评论可点）。
fn dynamic_card(d: &UpDynamic, cover_h: f64) -> Element {
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };
    let action = match d.kind {
        "视频" => "投稿了视频",
        "图文" => "发布了图文",
        "转发" => "转发了动态",
        _ => "发布了动态",
    };
    let mut rows: Vec<Element> = vec![
        hstack((
            border(
                Image::new_with_uri(crate::img_cache::display_uri(&d.avatar))
                    .decode_width(72)
                    .stretch(Stretch::UniformToFill)
                    .width(36.0)
                    .height(36.0),
            )
            .corner_radius(18.0),
            vstack((
                text_block(&d.uname)
                    .font_size(13.0)
                    .bold()
                    .foreground(TEXT_PRIMARY),
                caption(format!("{} {action}", d.pub_time)).foreground(TEXT_SECONDARY),
            ))
            .spacing(1.0),
        ))
        .spacing(8.0)
        .into(),
    ];
    if !d.text.is_empty() {
        rows.push(
            text_block(&d.text)
                .font_size(13.5)
                .wrap()
                .max_lines(3)
                .text_trimming(TextTrimming::CharacterEllipsis)
                .foreground(TEXT_PRIMARY)
                .into(),
        );
    }
    // 视频动态：大封面 + 信息条 + 标题（点击播放）
    if let Some(v) = &d.video {
        let cover_uri = crate::img_cache::display_uri(&v.cover);
        let cover: Element = grid((
            border(Element::Empty)
                .background(Color {
                    a: 255,
                    r: 0x1F,
                    g: 0x1F,
                    b: 0x24,
                })
                .horizontal_alignment(HorizontalAlignment::Stretch),
            Image::new_with_uri(cover_uri)
                .decode_width(640)
                .stretch(Stretch::UniformToFill)
                .horizontal_alignment(HorizontalAlignment::Stretch),
            border(
                text_block(format!(
                    "{}  {}播放  {}弹幕",
                    v.length,
                    crate::model::fmt_count(v.play),
                    crate::model::fmt_count(v.danmaku)
                ))
                .font_size(11.0)
                .foreground(white),
            )
            .background(Color {
                a: 140,
                r: 0,
                g: 0,
                b: 0,
            })
            .corner_radius(4.0)
            .padding(Thickness {
                left: 6.0,
                top: 3.0,
                right: 6.0,
                bottom: 3.0,
            })
            .margin(8.0)
            .horizontal_alignment(HorizontalAlignment::Left)
            .vertical_alignment(VerticalAlignment::Bottom),
            text_block("▶")
                .font_size(18.0)
                .foreground(white)
                .margin(10.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .vertical_alignment(VerticalAlignment::Bottom),
        ))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .into();
        rows.push(
            border(border(cover).corner_radius(8.0))
                .height(cover_h)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into(),
        );
        rows.push(
            text_block(&v.title)
                .font_size(13.5)
                .bold()
                .wrap()
                .max_lines(2)
                .text_trimming(TextTrimming::CharacterEllipsis)
                .foreground(TEXT_PRIMARY)
                .into(),
        );
    }
    // 配图（最多 3 张等宽一行，固定高度防塌缩）
    if !d.images.is_empty() {
        let mut imgs: Vec<Element> = d
            .images
            .iter()
            .map(|u| {
                border(
                    Image::new_with_uri(crate::img_cache::display_uri(u))
                        .decode_width(360)
                        .stretch(Stretch::UniformToFill)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .vertical_alignment(VerticalAlignment::Stretch),
                )
                .corner_radius(6.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into()
            })
            .collect();
        let n = imgs.len().max(1);
        let placed: Vec<Element> = imgs
            .drain(..)
            .enumerate()
            .map(|(i, el)| {
                border(el)
                    .grid_column(i as i32)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .into()
            })
            .collect();
        let img_grid: Element = grid(placed)
            .columns(std::iter::repeat_n(GridLength::STAR, n))
            .column_spacing(6.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into();
        rows.push(border(img_grid).height(150.0).into());
    }
    // 转发摘要（引用块）
    if let Some(orig) = &d.orig_text {
        rows.push(
            border(
                text_block(orig)
                    .font_size(12.5)
                    .wrap()
                    .selectable()
                    .foreground(TEXT_SECONDARY),
            )
            .background(Color {
                a: 24,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            })
            .corner_radius(6.0)
            .padding(10.0)
            .into(),
        );
    }
    // 操作行：转发 / 评论（可点） / 点赞（均分三列）
    let action_item = |icon: &str, label: &str| -> Element {
        hstack((
            text_block(icon).font_size(13.0).foreground(TEXT_SECONDARY),
            caption(label).foreground(TEXT_SECONDARY),
        ))
        .spacing(4.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .into()
    };
    let comment_action: Element = border(action_item(
        "💬",
        &crate::model::fmt_count(d.comment),
    ))
    .on_tapped({
        // 评论入口：视频动态 → 播放器评论区；图文/文字 → 动态评论窗口
        let vid = d.video.as_ref().map(|v| v.bvid.clone());
        let ctype = match d.kind {
            "图文" => 11i64,
            _ => 17i64,
        };
        let oid = d.id.parse::<i64>().unwrap_or(0);
        let excerpt = d.text.chars().take(24).collect::<String>();
        move || match &vid {
            Some(bvid) => crate::player_window::open_player_window(bvid.clone()),
            None => open_dynamic_comments(ctype, oid, excerpt.clone()),
        }
    })
    .into();
    let mut actions: Vec<Element> = vec![
        border(action_item("↗", "转发"))
            .grid_column(0)
            .into(),
        border(comment_action).grid_column(1).into(),
        border(action_item("👍", &crate::model::fmt_count(d.like)))
            .grid_column(2)
            .into(),
    ];
    let _ = &mut actions;
    rows.push(
        grid(actions)
            .columns([GridLength::STAR, GridLength::STAR, GridLength::STAR])
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into(),
    );
    border(vstack(rows).spacing(8.0).padding(14.0))
        .corner_radius(10.0)
        .background(CARD_BG)
        .border_brush(CARD_BORDER)
        .border_thickness(Thickness::uniform(1.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .into()
}

/// UP 主投稿视频卡片（封面 + 时长角标 + 标题 + 播放量/发布时间；点击打开播放）
///
/// `handlers` 由调用方按 bvid 缓存为稳定 `Callback`：重渲染时未变化的卡片
/// 命中 `can_skip_update`，跳过 diff 与事件重挂。`.with_key(v.bvid)` 让
/// reconciler 按 bvid 复用 native 控件，分页追加/排序重排时不会整片 remount
/// 重新解码封面（首页 feed_card 同款）。
fn up_video_card(
    v: &UpVideoItem,
    cover_h: f64,
    hovered: bool,
    handlers: crate::ui::home::CardHandlers,
) -> Element {
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };
    let cover_uri = crate::img_cache::display_uri(&v.cover);
    let cover: Element = grid((
        border(Element::Empty)
            .background(Color {
                a: 255,
                r: 0x1F,
                g: 0x1F,
                b: 0x24,
            })
            .height(cover_h)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        Image::new_with_uri(cover_uri)
            .decode_width(320)
            .stretch(Stretch::UniformToFill)
            .height(cover_h)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        border(text_block(&v.length).font_size(11.0).foreground(white))
            .background(Color {
                a: 150,
                r: 0,
                g: 0,
                b: 0,
            })
            .corner_radius(4.0)
            .padding(4.0)
            .margin(6.0)
            .horizontal_alignment(HorizontalAlignment::Right)
            .vertical_alignment(VerticalAlignment::Bottom),
    ))
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into();
    let cover = border(cover).corner_radius(8.0);
    let meta = if v.created > 0 {
        format!(
            "{}播放 · {}",
            crate::model::fmt_count(v.play),
            fmt_pub_relative(v.created)
        )
    } else {
        format!("{}播放", crate::model::fmt_count(v.play))
    };
    let text_rows: Vec<Element> = vec![
        text_block(&v.title)
            .font_size(15.0)
            .bold()
            .wrap()
            .max_lines(2)
            .text_trimming(TextTrimming::CharacterEllipsis)
            .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY })
            .into(),
        text_block(meta)
            .font_size(12.0)
            .foreground(TEXT_SECONDARY)
            .wrap()
            .max_lines(1)
            .text_trimming(TextTrimming::CharacterEllipsis)
            .into(),
    ];
    border(
        vstack((
            cover,
            vstack(text_rows)
                .spacing(6.0)
                .height(76.0)
                .vertical_alignment(VerticalAlignment::Top)
                .horizontal_alignment(HorizontalAlignment::Stretch),
        ))
        .spacing(10.0)
        .padding(12.0),
    )
    .corner_radius(10.0)
    .background(CARD_BG)
    .border_brush(if hovered { BILI_PINK() } else { CARD_BORDER })
    .border_thickness(Thickness::uniform(1.0))
    .on_tapped(handlers.0)
    .on_pointer_entered(handlers.1)
    .on_pointer_exited(handlers.2)
    .with_key(v.bvid.clone())
    .into()
}

/// 发布时间相对化：刚刚 / N分钟前 / N小时前 / N天前 / YYYY-MM-DD（完整年月日）
fn fmt_pub_relative(secs: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let diff = now.saturating_sub(secs);
    if diff < 60 {
        return "刚刚".into();
    }
    if diff < 3600 {
        return format!("{}分钟前", diff / 60);
    }
    if diff < 86_400 {
        return format!("{}小时前", diff / 3600);
    }
    if diff < 7 * 86_400 {
        return format!("{}天前", diff / 86_400);
    }
    let ts = jiff::Timestamp::from_second(secs as i64)
        .unwrap_or_else(|_| jiff::Timestamp::from_second(0).expect("epoch"));
    let z = ts.to_zoned(jiff::tz::TimeZone::system());
    format!(
        "{}-{:02}-{:02}",
        z.date().year(),
        z.date().month() as u32,
        z.date().day() as u32
    )
}

// ===================== 动态评论窗口 =====================

/// 打开动态评论窗口（图文/文字动态的评论区；视频动态直接走播放器）。
/// `ctype`: 11=图片动态 17=文字动态（B 站评论 type）；`oid`: dynamic_id。
pub fn open_dynamic_comments(ctype: i64, oid: i64, excerpt: String) {
    DYN_CMT_WINDOW.with(|slot| {
        if let Some(h) = slot.borrow().as_ref() {
            h.close();
        }
    });
    let saved = crate::cdn::backdrop_name();
    let mut window = ReactorWindow::new()
        .title(format!(
            "动态评论 · {}…",
            excerpt.chars().take(12).collect::<String>()
        ))
        .inner_size(560.0, 720.0);
    match saved.as_str() {
        "mica_alt" => window = window.backdrop(Backdrop::MicaAlt),
        "acrylic" => window = window.backdrop(Backdrop::Acrylic),
        _ => window = window.backdrop(Backdrop::Acrylic),
    }
    let excerpt2 = excerpt.clone();
    let ex3 = excerpt2.clone();
    match window.render(move |cx| dynamic_comments_view(cx, ctype, oid, ex3.clone())) {
        Ok(h) => DYN_CMT_WINDOW.with(|slot| *slot.borrow_mut() = Some(h)),
        Err(e) => eprintln!("[dyn-cmt] 打开动态评论窗口失败: {e}"),
    }
}

/// 动态评论列表组件：游标分页 + 无限滚动（只读浏览，不发评）。
fn dynamic_comments_view(cx: &mut RenderCx, ctype: i64, oid: i64, excerpt: String) -> Element {
    let comments = cx.use_ref(Arc::new(Mutex::new(Vec::<crate::model::CommentItem>::new())));
    let cursor = cx.use_ref(Arc::new(Mutex::new(None::<String>)));
    let is_end = cx.use_ref(Arc::new(AtomicBool::new(false)));
    let total = cx.use_ref(Arc::new(Mutex::new(0u64)));
    let load_req = cx.use_state(1u32);
    let more_req = cx.use_state(0u32);
    let more_seq = cx.use_ref(Arc::new(AtomicU64::new(0)));
    let (mutation, trigger) = cx.use_mutation::<()>();

    cx.use_effect((load_req.0,), {
        let comments = comments.borrow().clone();
        let cursor = cursor.borrow().clone();
        let is_end = is_end.borrow().clone();
        let total = total.borrow().clone();
        let trig = trigger.clone();
        move || {
            let c2 = comments.clone();
            let cur2 = cursor.clone();
            let end2 = is_end.clone();
            let total2 = total.clone();
            let t = trig.clone();
            t.fire(move || match crate::service::comment::list_typed(ctype, oid, true, None) {
                Ok(p) => {
                    let n = p.items.len();
                    *c2.lock().unwrap() = p.items;
                    *total2.lock().unwrap() = p.total;
                    *cur2.lock().unwrap() = p.next_offset;
                    end2.store(p.is_end || n == 0, Ordering::Relaxed);
                    Ok(())
                }
                Err(e) => Err(e),
            });
        }
    });
    cx.use_effect((more_req.0,), {
        let comments = comments.borrow().clone();
        let cursor = cursor.borrow().clone();
        let is_end = is_end.borrow().clone();
        let trig = trigger.clone();
        move || {
            if more_req.0 == 0 || is_end.load(Ordering::Relaxed) {
                return;
            }
            let c2 = comments.clone();
            let cur2 = cursor.clone();
            let end2 = is_end.clone();
            let t = trig.clone();
            t.fire(move || {
                // 只借出游标（Option<String>）：翻页每次都会进这里，克隆后
                // 立即 move 进请求，直接 take 出来即可（游标随后被新值覆盖）
                let Some(offset) = cur2.lock().unwrap().clone() else {
                    return Ok(());
                };
                match crate::service::comment::list_typed(ctype, oid, true, Some(offset)) {
                    Ok(p) => {
                        let n = p.items.len();
                        c2.lock().unwrap().extend(p.items);
                        *cur2.lock().unwrap() = p.next_offset;
                        end2.store(p.is_end || n == 0, Ordering::Relaxed);
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            });
        }
    });

    // 渲染路径持锁借用（不 clone 整表）：动态评论可达数百条（每条 3 个
    // String），每次重渲染（滚动触底/加载信号都会触发）整表深拷贝一遍
    // 纯属浪费。guard 存活到本渲染函数结束，使用点全是只读借用。
    let comments_ref = comments.borrow();
    let items = comments_ref.lock().unwrap();
    let total_val = *total.borrow().lock().unwrap();
    let is_end_val = is_end.borrow().load(Ordering::Relaxed);
    let loading = matches!(&mutation, MutationState::Loading);

    let header = vstack((
        text_block(format!("评论 · {}", crate::model::fmt_count(total_val)))
            .font_size(15.0)
            .bold()
            .foreground(TEXT_PRIMARY),
        caption(format!("动态：{excerpt}…")).foreground(TEXT_SECONDARY),
    ))
    .spacing(4.0)
    .horizontal_alignment(HorizontalAlignment::Stretch);

    let body: Element = if loading && items.is_empty() {
        vstack((ProgressRing::indeterminate().width(36.0).height(36.0),))
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .into()
    } else if items.is_empty() {
        vstack((caption("还没有评论").foreground(TEXT_SECONDARY),))
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .into()
    } else {
        let rows: Vec<Element> = items
            .iter()
            .map(|c| {
                border(
                    grid((
                        Image::new_with_uri(&c.avatar)
                            .decode_width(72)
                            .stretch(Stretch::UniformToFill)
                            .width(32.0)
                            .height(32.0),
                        vstack((
                            hstack((
                                text_block(&c.uname)
                                    .font_size(12.0)
                                    .bold()
                                    .foreground(TEXT_PRIMARY),
                                caption(fmt_pub_relative(c.ctime.max(0) as u64))
                                    .foreground(TEXT_SECONDARY),
                            ))
                            .spacing(8.0),
                            text_block(&c.message)
                                .font_size(13.0)
                                .wrap()
                                .selectable()
                                .foreground(TEXT_PRIMARY),
                            caption(format!(
                                "👍 {}",
                                crate::model::fmt_count(c.like.max(0) as u64)
                            ))
                            .foreground(TEXT_SECONDARY),
                        ))
                        .spacing(3.0)
                        .grid_column(1),
                    ))
                    .columns([GridLength::Auto, GridLength::STAR])
                    .column_spacing(8.0),
                )
                .padding(Thickness {
                    left: 0.0,
                    top: 8.0,
                    right: 0.0,
                    bottom: 8.0,
                })
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into()
            })
            .collect();
        let mut sections: Vec<Element> = vec![
            vstack(rows)
                .spacing(0.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into(),
        ];
        sections.push(load_footer(loading, is_end_val));
        vstack(sections)
            .spacing(8.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into()
    };

    let scroller = scroll_viewer(vstack((header, body)).spacing(12.0))
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible);
    let scroller = {
        let set_more = more_req.1.clone();
        let seq_a = more_seq.borrow().clone();
        let _end = is_end.borrow().clone();
        scroller.on_view_changed(move |offset, scrollable| {
            if scrollable > 0.0 && offset + 450.0 >= scrollable {
                set_more.call(seq_a.fetch_add(1, Ordering::Relaxed) as u32 + 1);
            }
        })
    };
    grid((border(scroller).grid_row(0).grid_column(0),))
        .rows([GridLength::STAR])
        .columns([GridLength::STAR])
        .padding(16.0)
        .into()
}
