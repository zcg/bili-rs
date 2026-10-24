# 功能地图

## 功能: 推荐流
- 状态: 可用
- 简介: 打开就能刷的双列卡片墙，滚到底自动加载下一屏。
- 证据: src/ui/page/home.rs, src/ui/card.rs, src/ui/virtual_grid.rs, src/core/image_cache.rs, src/api/popular.rs
- 依赖: 无

## 功能: 看视频
- 状态: 可用
- 简介: 点开视频就在应用内播放，画面由播放内核直接渲染，不走网页。
- 证据: src/window/player.rs, src/api/video.rs, src/api/cdn.rs, src/api/cdn_nodes.rs, src/playback/mod.rs, src/playback/policy.rs, src/playback/url_ttl.rs, src/core/sprite.rs

### 子项: 播放控制栏
- 状态: 可用
- 简介: 拖进度、调音量、改倍速、切分P。
- 证据: src/window/player.rs

### 子项: 全屏
- 状态: 可用
- 简介: 画面铺满屏幕，控制栏与弹幕保留，Esc 退出。
- 证据: src/window/player.rs

### 子项: 弹幕
- 状态: 可用
- 简介: 画面上滚动的实时评论，可开关、可调密度与速度。
- 证据: src/prefs/danmaku.rs, src/core/danmaku_merge.rs

### 子项: 相关视频
- 状态: 可用
- 简介: 播放器旁列出相关视频，点一下无缝换片。
- 证据: src/api/video.rs

### 子项: 评论区
- 状态: 可用
- 简介: 一级评论加可展开的二级回复，可按热度翻页。
- 证据: src/api/comment.rs

## 功能: 搜索
- 状态: 可用
- 简介: 输入关键词找视频，结果分页展示。
- 证据: src/ui/page/search.rs, src/api/video.rs

## 功能: 扫码登录
- 状态: 可用
- 简介: 手机扫码登录，登录态可持久化并自动续期。
- 证据: src/ui/page/login.rs, src/qr.rs, src/api/auth.rs

## 功能: 直播观看
- 状态: 可用
- 简介: 看直播并跟弹幕，直播信息实时刷新。
- 证据: src/ui/page/live.rs, src/window/live.rs, src/api/live.rs

## 功能: 番剧与排行榜
- 状态: 可用
- 简介: 按排行榜挑番剧，点进去就能看。
- 证据: src/ui/page/pgc_rank.rs, src/window/pgc.rs, src/api/pgc.rs, src/api/season_rank.rs, src/api/season_timeline.rs, src/api/zone.rs

## 功能: UP主主页
- 状态: 可用
- 简介: 看某个UP主的作品与资料。
- 证据: src/window/up.rs, src/api/up.rs

## 功能: 专栏文章
- 状态: 可用
- 简介: 阅读专栏正文与配图。
- 证据: src/window/article.rs, src/api/article.rs

## 功能: 我的
- 状态: 可用
- 简介: 个人信息卡、常用入口与退出登录。
- 证据: src/ui/page/me.rs, src/api/fav.rs

## 功能: 设置中心
- 状态: 可用
- 简介: 外观、播放、弹幕、字幕、网络等偏好都能改，改完能记住。
- 证据: src/ui/page/settings.rs, src/prefs/appearance.rs, src/prefs/audio.rs, src/prefs/danmaku.rs, src/prefs/feed_mode.rs, src/prefs/font.rs, src/prefs/net_adaptive.rs, src/prefs/playback.rs, src/prefs/sponsorblock.rs, src/prefs/subtitle.rs, src/prefs/theme.rs, src/core/storage.rs

## 功能: 浅色深色双主题
- 状态: 可用
- 简介: 跟随系统或手动切换，整窗一致换肤。
- 证据: src/prefs/theme.rs

## 功能: 窗口外观定制
- 状态: 可用
- 简介: 换窗口背景材质、调圆角与透明效果。
- 证据: src/ui/appearance_window.rs, src/prefs/appearance.rs, src/ui/color_picker_window.rs

## 功能: 人机验证
- 状态: 可用
- 简介: 遇到平台风控时弹出滑块验证，通过后继续使用。
- 证据: src/window/risk_verify.rs, src/api/risk_control.rs
