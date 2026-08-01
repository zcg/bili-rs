//! 应用外壳 + 页面路由
//!
//! 主窗口只承载首页/我的/设置。视频详情与播放器在独立播放窗口
//! （player_window.rs，专用 UI 线程）——播放渲染不再拖累主窗口。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows_reactor::*;

use crate::model::FeedItem;
use crate::player_window;
use crate::service;
use crate::ui;

/// 背景材质名 → 选项（持久化恢复）
fn backdrop_from_name(name: &str) -> ui::settings::BackdropOption {
    match name {
        "mica_alt" => ui::settings::BackdropOption::MicaAlt,
        "acrylic" => ui::settings::BackdropOption::Acrylic,
        "none" => ui::settings::BackdropOption::None,
        _ => ui::settings::BackdropOption::Mica,
    }
}

/// 页面路由（无 Detail——详情在独立播放窗口）
#[derive(Clone, PartialEq)]
enum Route {
    Home,
    Me,
    Settings,
}

pub fn app(cx: &mut RenderCx) -> Element {
    // ===================== 固定 hooks 序列 =====================
    let route = cx.use_state(Route::Home);

    // 首页数据
    let feed = cx.use_ref(Arc::new(Mutex::new(Vec::<FeedItem>::new())));
    let feed_error = cx.use_ref(Arc::new(Mutex::new(None::<String>)));
    let feed_page = cx.use_state((1u32, 1u32));
    let (feed_mutation, feed_trigger) = cx.use_mutation::<()>();

    // CDN 测速结果 + 请求开关 + 选择版本
    let cdn_speeds = cx.use_ref(Arc::new(Mutex::new(Vec::<(String, f64)>::new())));
    let cdn_test_request = cx.use_state(0u32);
    let cdn_version = cx.use_state(0u32);
    let (cdn_mutation, cdn_trigger) = cx.use_mutation::<()>();
    // 背景材质（从持久化恢复）
    let backdrop = cx.use_state(backdrop_from_name(&crate::cdn::backdrop_name()));
    // FPS 面板（诊断主窗口流畅度）
    let fps_text = cx.use_state("UI -- fps".to_string());
    // Rendering revoker 持有（丢弃即注销事件）
    let rendering = cx.use_ref::<Option<Rendering>>(None);

    // ===================== effects =====================
    // 首页加载 / 滚动分页（仅 Route::Home 时执行）
    cx.use_effect((feed_page.0, route.0.clone()), {
        let feed = feed.borrow().clone();
        let feed_error = feed_error.borrow().clone();
        let trigger = feed_trigger.clone();
        let route = route.0.clone();
        move || {
            if !matches!(&route, Route::Home) {
                return;
            }
            let (fresh_idx, fetch_row) = feed_page.0;
            let feed2 = feed.clone();
            let err2 = feed_error.clone();
            let trig = trigger.clone();
            trig.fire(move || {
                match service::video::feed_page(fresh_idx, fetch_row) {
                    Ok(list) => {
                        let mut guard = feed2.lock().unwrap();
                        if fresh_idx == 1 && fetch_row == 1 {
                            *guard = list;
                        } else {
                            guard.extend(list);
                        }
                        drop(guard);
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

    // CDN 测速：串行执行（并行会分薄带宽导致每测速都很慢）
    cx.use_effect(cdn_test_request.0, {
        let speeds = cdn_speeds.borrow().clone();
        let trigger = cdn_trigger.clone();
        move || {
            if cdn_test_request.0 == 0 {
                return;
            }
            let speeds2 = speeds.clone();
            let trig = trigger.clone();
            trig.fire(move || {
                for cdn in crate::cdn::CDN_LIST {
                    if cdn.host.is_empty() {
                        continue;
                    }
                    match service::video::cdn_speed_test(&cdn) {
                        Ok(mb_s) => {
                            let mut guard = speeds2.lock().unwrap();
                            if let Some(slot) = guard.iter_mut().find(|(n, _)| *n == cdn.name) {
                                slot.1 = mb_s;
                            } else {
                                guard.push((cdn.name.to_string(), mb_s));
                            }
                            drop(guard);
                            std::fs::write(
                                std::env::temp_dir().join("bili-rs-cdn-test.log"),
                                format!("{} ok {mb_s:.2} MB/s\n", cdn.name),
                            )
                            .ok();
                        }
                        Err(_) => {}
                    }
                }
                Ok(())
            });
        }
    });

    // UI 帧计数（FPS 面板：Rendering 事件计数）
    cx.use_effect((), {
        let rendering = rendering.clone();
        move || {
            if let Ok(r) = on_rendering(move || {
                MAIN_UI_FRAMES.fetch_add(1, Ordering::Relaxed);
            }) {
                rendering.set(Some(r));
            }
        }
    });

    // 每秒刷新主窗口 FPS（use_ref 持有，随组件销毁释放）
    let fps_timer = cx.use_ref::<Option<DispatcherTimer>>(None);
    cx.use_effect((), {
        let fps_timer = fps_timer.clone();
        let set_fps = fps_text.1.clone();
        move || {
            if let Ok(t) = DispatcherTimer::new(Duration::from_secs(1), move || {
                static LAST: AtomicU64 = AtomicU64::new(0);
                let frames = MAIN_UI_FRAMES.load(Ordering::Relaxed);
                let fps = frames.saturating_sub(LAST.swap(frames, Ordering::Relaxed));
                set_fps.call(format!("UI {fps} fps"));
            }) {
                *fps_timer.borrow_mut() = Some(t);
            }
        }
    });

    // ===================== 渲染 =====================
    let selected_tag = match &route.0 {
        Route::Home => "home",
        Route::Me => "me",
        Route::Settings => "settings",
    }
    .to_string();

    let set_route = route.1.clone();
    let content: Element = match &route.0 {
        Route::Home => vstack((group(vec![ui::home::home_ui(
            cx,
            feed.borrow().lock().unwrap().clone(),
            feed_error.borrow().lock().unwrap().clone(),
            {
                // 点击卡片 → 打开独立播放窗口
                move |bvid: String| {
                    player_window::open_player_window(bvid);
                }
            },
            {
                let set_page = feed_page.1.clone();
                move || {
                    let (fresh_idx, fetch_row) = feed_page.0;
                    set_page.call((fresh_idx + 12, fetch_row + 1));
                }
            },
            matches!(&feed_mutation, MutationState::Loading),
        )])
        .with_key("page:home"),))
        .into(),
        Route::Me => vstack((group(vec![ui::me::me_ui(cx, {
            let set_route = set_route.clone();
            move || set_route.call(Route::Settings)
        })])
        .with_key("page:me"),))
        .into(),
        Route::Settings => vstack((group(vec![ui::settings::settings_ui(
            cx,
            &cdn_speeds.borrow().lock().unwrap().clone(),
            matches!(&cdn_mutation, MutationState::Loading),
            {
                let set_version = cdn_version.1.clone();
                move |name: String| {
                    crate::cdn::select(&name);
                    set_version.call(cdn_version.0 + 1); // 即时反馈选中态
                }
            },
            {
                let set_req = cdn_test_request.1.clone();
                move || {
                    set_req.call(cdn_test_request.0 + 1);
                }
            },
            {
                let set_route = set_route.clone();
                move || set_route.call(Route::Me)
            },
            backdrop.0,
            {
                let set_state = backdrop.1.clone();
                move |option| {
                    use windows_reactor::Backdrop as B;
                    let b = match option {
                        ui::settings::BackdropOption::Mica => Some(B::Mica),
                        ui::settings::BackdropOption::MicaAlt => Some(B::MicaAlt),
                        ui::settings::BackdropOption::Acrylic => Some(B::Acrylic),
                        ui::settings::BackdropOption::None => None,
                    };
                    windows_reactor::set_backdrop(b);
                    let name = match option {
                        ui::settings::BackdropOption::Mica => "mica",
                        ui::settings::BackdropOption::MicaAlt => "mica_alt",
                        ui::settings::BackdropOption::Acrylic => "acrylic",
                        ui::settings::BackdropOption::None => "none",
                    };
                    crate::cdn::select_backdrop(name);
                    set_state.call(option);
                }
            },
            {
                // 解码模式切换：持久化（播放窗口创建 Player 时读取）
                let set_version = cdn_version.1.clone();
                move |mode: String| {
                    crate::cdn::select_decode(&mode);
                    set_version.call(cdn_version.0 + 1);
                }
            },
        )])
        .with_key("page:settings"),))
        .into(),
    };

    let menu_items = vec![
        NavViewItem::new("首页").icon(Symbol::Home).tag("home"),
        NavViewItem::new("我的").icon(Symbol::Contact).tag("me"),
        NavViewItem::new("设置").icon(Symbol::Setting).tag("settings"),
    ];

    // 自定义标题栏 + NavigationView 主体 + FPS 面板（右下角）
    let main_content: Element = vstack((
        TitleBar::new("Bili-rs").back_button_visible(false),
        NavigationView::new(menu_items, content)
            .selected_tag(selected_tag)
            .on_selection_changed({
                let set_route = route.1.clone();
                move |tag: String| match tag.as_str() {
                    "home" => set_route.call(Route::Home),
                    "me" => set_route.call(Route::Me),
                    "settings" => set_route.call(Route::Settings),
                    _ => {}
                }
            })
            .pane_title("Bili-rs")
            .auto_suggest_placeholder("搜索视频 / UP主 / 分区……")
            .pane_display_mode(NavigationViewPaneDisplayMode::Left)
            .open_pane_length(200.0)
            .settings_visible(false),
    ))
    .into();
    let fps_overlay: Element = border(
        text_block(&fps_text.0)
            .font_size(11.0)
            .foreground(Color {
                a: 230,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            }),
    )
    .background(Color {
        a: 120,
        r: 0x10,
        g: 0x10,
        b: 0x14,
    })
    .corner_radius(4.0)
    .padding(6.0)
    .margin(8.0)
    .horizontal_alignment(HorizontalAlignment::Right)
    .vertical_alignment(VerticalAlignment::Bottom)
    .into();
    grid((main_content, fps_overlay)).into()
}

/// 主窗口 UI 帧计数（FPS 面板）
static MAIN_UI_FRAMES: AtomicU64 = AtomicU64::new(0);
