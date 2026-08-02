//! 应用外壳 + 页面路由
//!
//! 主窗口只承载首页/我的/设置。视频详情与播放器在独立播放窗口
//! （player_window.rs，专用 UI 线程）——播放渲染不再拖累主窗口。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows_reactor::*;

use crate::model::{FeedItem, SearchResultItem};
use crate::player_window;
use crate::service;
use crate::service::auth::LoginUser;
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
    Search(String),
    Me,
    Settings,
}

pub fn app(cx: &mut RenderCx) -> Element {
    // ===================== 固定 hooks 序列 =====================
    let route = cx.use_state(Route::Home);
    // 窗口客户区尺寸（DIP；resize 时自动重渲染——首页瀑布流列数随宽度调整）
    let inner_size = cx.use_inner_size();

    // 首页数据
    let feed = cx.use_ref(Arc::new(Mutex::new(Vec::<FeedItem>::new())));
    let feed_error = cx.use_ref(Arc::new(Mutex::new(None::<String>)));
    let feed_page = cx.use_state((1u32, 1u32));
    // 刷新计数：点击刷新按钮 +1，强制 effect 重拉（分页值可能不变，
    // 仅靠 set_page((1,1)) 在已是首页时不触发重渲染）
    let feed_refresh = cx.use_state(0u32);
    let (feed_mutation, feed_trigger) = cx.use_mutation::<()>();

    // 搜索数据（keyword 驱动；切走再切回保留上次结果）
    let search_keyword = cx.use_state(String::new());
    let search_items = cx.use_ref(Arc::new(Mutex::new(Vec::<SearchResultItem>::new())));
    let search_total = cx.use_ref(Arc::new(Mutex::new(0u64)));
    let search_error = cx.use_ref(Arc::new(Mutex::new(None::<String>)));
    let search_page = cx.use_state(1u32);
    let (search_mutation, search_trigger) = cx.use_mutation::<()>();

    // 登录：弹窗开关 + 登录态（从持久化 cookie 恢复）
    let login_open = cx.use_state(false);
    let logged_in = cx.use_state(crate::service::auth::is_logged_in());

    // ===== 页面组件 hooks（固定序列）=====
    // 路由切换时 app() 的 match 只改变"渲染哪个页面"，不改变 hook 槽位。
    // 任何页面组件内部都不得再调用 cx.use_* —— hooks 必须全部在此声明，
    // 否则切路由时槽位类型错配 → reactor panic（"hook called in different order"）。
    // 首页/搜索页 hover 索引
    let home_hover = cx.use_state(None::<usize>);
    let search_hover = cx.use_state(None::<usize>);
    // 我的页用户信息（后台 nav 接口；登录态变化时自动重拉）
    let me_acct = cx.use_resource(
        |(logged_in,): (bool,)| -> std::result::Result<Option<LoginUser>, String> {
            if logged_in {
                service::auth::nav()
            } else {
                Ok(None)
            }
        },
        (logged_in.0,),
    );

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
    // 首页加载 / 滚动分页 / 刷新（仅 Route::Home 时执行）
    cx.use_effect((feed_page.0, feed_refresh.0, route.0.clone()), {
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

    // 搜索：keyword/page 变化时拉取（页 1 清空续传，其余追加）
    cx.use_effect((search_keyword.0.clone(), search_page.0), {
        let kw = search_keyword.0.clone();
        let items = search_items.borrow().clone();
        let total = search_total.borrow().clone();
        let err = search_error.borrow().clone();
        let trigger = search_trigger.clone();
        move || {
            if kw.is_empty() {
                return;
            }
            let kw2 = kw.clone();
            let items2 = items.clone();
            let total2 = total.clone();
            let err2 = err.clone();
            let trig = trigger.clone();
            trig.fire(move || {
                match service::video::search_videos(&kw2, search_page.0) {
                    Ok((list, t)) => {
                        let mut guard = items2.lock().unwrap();
                        if search_page.0 == 1 {
                            *guard = list;
                        } else {
                            guard.extend(list);
                        }
                        drop(guard);
                        *total2.lock().unwrap() = t;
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
                    if let Ok(mb_s) = service::video::cdn_speed_test(cdn) {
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
        Route::Search(_) => "search",
        Route::Me => "me",
        Route::Settings => "settings",
    }
    .to_string();

    let set_route = route.1.clone();
    let content: Element = match &route.0 {
        Route::Home => {
            // 瀑布流列数随窗口宽度动态调整：默认窗口（工作区 70%≈900DIP）4 列，
            // 拉大逐步增列，最大化（≥1180DIP）6 列。分档避免 resize 时列数抖动。
            let cols = match inner_size.width {
                w if w < 980.0 => 4,
                w if w < 1180.0 => 5,
                _ => 6,
            };
            vstack((group(vec![ui::home::home_ui(
                cols,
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
                home_hover.0,
                {
                    let set = home_hover.1.clone();
                    move |h: Option<usize>| set.call(h)
                },
            )]),))
            .with_key("page:home")
            .into()
        }
        Route::Search(keyword) => vstack((group(vec![ui::search::search_ui(
            keyword.clone(),
            search_items.borrow().lock().unwrap().clone(),
            *search_total.borrow().lock().unwrap(),
            search_page.0,
            search_error.borrow().lock().unwrap().clone(),
            matches!(&search_mutation, MutationState::Loading),
            {
                // 点击结果 → 打开独立播放窗口
                move |bvid: String| {
                    player_window::open_player_window(bvid);
                }
            },
            {
                let set_page = search_page.1.clone();
                move || {
                    set_page.call(search_page.0 + 1);
                }
            },
            search_hover.0,
            {
                let set = search_hover.1.clone();
                move |h: Option<usize>| set.call(h)
            },
        )]),))
        .with_key("page:search")
        .into(),
        Route::Me => vstack((group(vec![ui::me::me_ui(
            logged_in.0,
            me_acct.clone(),
            {
                let set_open = login_open.1.clone();
                move || set_open.call(true)
            },
            {
                let set_logged = logged_in.1.clone();
                move || {
                    let _ = crate::service::auth::logout();
                    set_logged.call(false);
                }
            },
            {
                let set_route = set_route.clone();
                move || set_route.call(Route::Settings)
            },
        )]),))
        .with_key("page:me")
        .into(),
        Route::Settings => vstack((group(vec![ui::settings::settings_ui(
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
        )]),))
        .with_key("page:settings")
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
            .on_query_submitted({
                let set_route = route.1.clone();
                let set_keyword = search_keyword.1.clone();
                let set_page = search_page.1.clone();
                move |keyword: String| {
                    let kw = keyword.trim().to_string();
                    if kw.is_empty() {
                        return;
                    }
                    set_keyword.call(kw.clone());
                    set_page.call(1); // 新搜索从第 1 页开始
                    set_route.call(Route::Search(kw));
                }
            })
            .pane_display_mode(NavigationViewPaneDisplayMode::Left)
            .open_pane_length(200.0)
            .settings_visible(false)
            .back_button_visible(false),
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
    // 右上角标题栏按钮（最大化/最小化/关闭）下方：标题栏标准高度 ~48，
    // top=60 让 FPS 落在标题栏下方那一小块，不重叠。
    .margin(Thickness {
        left: 0.0,
        top: 60.0,
        right: 8.0,
        bottom: 0.0,
    })
    .horizontal_alignment(HorizontalAlignment::Right)
    .vertical_alignment(VerticalAlignment::Top)
    .into();
    // 首页浮动刷新按钮（仅首页显示，右下角）：点击重置分页回第一页重拉。
    // 叠加在主窗口根 grid（与 FPS 面板同层）——scroll_viewer 上叠放浮动
    // 控件交互不可靠且随滚动区裁剪，根 grid 层固定视口右下角。
    let home_refresh: Element = if matches!(&route.0, Route::Home) {
        // 加载中显示白色转圈（ProgressRing），完成后恢复 ↻——给点击明确的
        // 动画反馈，避免"以为没反应"连点触发多次刷新。
        let loading = matches!(&feed_mutation, MutationState::Loading);
        let inner: Element = if loading {
            ProgressRing::indeterminate()
                .width(22.0)
                .height(22.0)
                .foreground(Color {
                    a: 255,
                    r: 0xFF,
                    g: 0xFF,
                    b: 0xFF,
                })
                .into()
        } else {
            text_block("↻")
                .font_size(22.0)
                .foreground(Color {
                    a: 255,
                    r: 0xFF,
                    g: 0xFF,
                    b: 0xFF,
                })
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .into()
        };
        border(inner)
            .background(Color {
                a: 255,
                r: 0xFB,
                g: 0x72,
                b: 0x99,
            })
            .corner_radius(24.0)
            .width(48.0)
            .height(48.0)
            .margin(16.0)
            .horizontal_alignment(HorizontalAlignment::Right)
            .vertical_alignment(VerticalAlignment::Bottom)
            .on_tapped({
                let set_page = feed_page.1.clone();
                let set_refresh = feed_refresh.1.clone();
                let refresh = feed_refresh.0;
                move || {
                    if loading {
                        return; // 加载中忽略点击，防止连发刷新
                    }
                    set_page.call((1, 1));
                    // 分页值可能在 (1,1) 不变，靠计数递增强制 effect 重拉
                    set_refresh.call(refresh + 1);
                }
            })
            .into()
    } else {
        Element::Empty
    };
    grid((main_content, home_refresh, fps_overlay, ui::login::login_dialog(
        cx,
        login_open.0,
        {
            let set_open = login_open.1.clone();
            move || set_open.call(false)
        },
        {
            let set_logged = logged_in.1.clone();
            move || set_logged.call(true)
        },
    )))
    .into()
}

/// 主窗口 UI 帧计数（FPS 面板）
static MAIN_UI_FRAMES: AtomicU64 = AtomicU64::new(0);
