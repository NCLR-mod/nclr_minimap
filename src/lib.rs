//! NCLR 小地图 / 全屏地图 / 路点（v0.2.0）。
//!
//! 0.2.0 换成 Xaero's Minimap（NCLR 版）那套：
//!
//! 1. **角落小地图交给引擎画**：`Hooks::minimap` 只交出「贴哪个角、多大、几格一像素、
//!    转不转、圆不圆」，地形、水、明暗、刷新全是游戏自己的地图，模组不采样、不贴色块。
//! 2. **大地图是一张真正的 mod 屏幕**：`host.mod_screen_open` 开、`mod_screen_close` 关，
//!    按 M / Esc / 屏幕上的「关闭」都能收起来（0.1.x 只能按 M，触屏没有 M 就关不掉）。
//!    屏幕铺满整个窗口，地图格按 `client_surface_heights` + 原版地图色现采现缓存。
//! 3. **打开大地图时别的模组的按钮不画**：屏幕一开，`host.mod_screen()` 就不是 None，
//!    小地图和 sight / bridge / soulwalk 的 HUD 按钮都靠这一句让位。
mod beams;
mod cfg;
mod footsteps;
mod hud;
mod map;
mod profiles;
mod waypoints;
mod waypoint_coords;

use mod_api::{
    ClientHost, ClientTickPreEvent, ClientLevelUnloadEvent, ClientStoppingEvent, Flow, GuiRenderPostEvent, Hooks, KeyConflictContext,
    KeyRegistration, Minimap, MinimapEvent, Registrar, RegistrationContext, RenderGuiPostEvent, ScreenCharTypedPreEvent,
    ScreenKeyPressedPreEvent, ScreenKeyReleasedPreEvent, ScreenMouseButtonPressedPreEvent, ScreenMouseButtonReleasedPreEvent,
    ScreenMouseDraggedPreEvent, ScreenMouseScrolledPreEvent, ScreenRenderPostEvent,
    SettingChangedEvent, SubmitCustomGeometryEvent, TouchInputEvent,
};

#[derive(Default)]
struct MinimapMod;

#[mod_api::horizon_mod]
impl Hooks for MinimapMod {
    fn register(&self, registrar: &mut dyn Registrar, _cx: &RegistrationContext) {
        cfg::register(registrar);
        registrar.register_key_mapping(
            KeyRegistration::new("open_map", "key.keyboard.m")
                .label("打开/关闭地图")
                .category("NCLR 小地图")
                .context(KeyConflictContext::InGame),
        );
    }

    fn client_tick_pre(&self, host: &mut dyn ClientHost, _event: &mut ClientTickPreEvent) {
        cfg::tick(host);
        // 上一帧里按下的「关闭」在这里真正关屏幕。
        // Persist/session switch before actions even in menus. With pending
        // archive recovery, allow the close button but never sample the new world
        // into the old world's archive or send a deferred old-world teleport.
        map::persist_tick(host);
        footsteps::tick(host);
        map::poll_close(host);
        waypoints::ensure(host);
        if !host.playing() {
            return;
        }
        // Deferred coordinates are valid only for the matching world.
        map::poll_landing(host);
        let mobs = cfg::cfg().mobs;
        map::tick_scan(host, mobs);
        // 地图菜单里点的「传送」：输入钩子只有 `&dyn ClientHost`（发不了聊天），
        // 命令先存在 map 里，在这里用 `&mut` 发出去——等同玩家自己敲 `/tp`。
        if let Some(line) = map::take_teleport() {
            if host.send_chat(&line).is_err() {
                // 发不出去（聊天被拦）：提示发送失败（WASM 端没有剪贴板接口）。
                let _ = host.chat_line(mod_api::Text::literal("传送指令发送失败"));
            }
        }
        // 0.10.0：角落地形交给引擎 minimap hook，不再由模组逐列采样。
        // M 键走注册的按键映射：键位可以在「控制」里改，也不会和输入框抢。
        map::poll_open_mapping(host);
        // 0.6.5：每 10 tick 扫一次附近实体（`level.all_entities` + 每个实体问一次坐标/类型）
        // 这一块整个停掉了。它是这个模组里唯一持续问宿主要大量数据的地方，
        // 也是"只装这一个模组、连大地图都不开、玩一分钟左右就整包被杀"时唯一还能怀疑的常驻开销。
        // 生物点跟着一起不画（`hud.rs` 里那段已经删掉），路点、传送、地图都不受影响。
        // if cfg::ticks() % 10 == 0 {
        //     map::scan_markers(host);
        // }
    }

    fn client_level_unload(&self, host: &mut dyn ClientHost, _: &mut ClientLevelUnloadEvent<'_>) {
        map::checkpoint_lifecycle(host);
        profiles::close(host);
        profiles::invalidate();
        footsteps::pause();
        waypoints::clear_temporary();
    }
    fn client_stopping(&self, host: &mut dyn ClientHost, _: &mut ClientStoppingEvent) {
        map::checkpoint_lifecycle(host);
        waypoint_coords::clear();
        footsteps::reset();
        waypoints::clear_temporary();
    }

    /// 角落小地图交给引擎绘制（与 Xaero 移植版相同）。
    ///
    /// 模组只在 `render_gui_post` 里叠加路点、坐标和外框；地形采样、区块贴图、
    /// 圆形裁剪、玩家箭头和指北标记都走宿主实现，避免 WASM 侧每帧重建矩形。
    fn minimap(&self, host: &dyn ClientHost, _event: &mut MinimapEvent) -> Option<Minimap> {
        if !host.playing() {
            return None;
        }
        hud::ensure_layout(host);
        let cfg = cfg::cfg();
        if !cfg.map {
            return None;
        }
        Some(Minimap {
            corner: hud::corner_of(cfg.corner),
            size: hud::size_now(cfg),
            blocks_per_pixel: cfg::zoom_of(cfg),
            rotate: cfg.rotate,
            round: cfg.round,
        })
    }

    /// 0.11.2：小地图覆盖层（外框、坐标、路点、拖动高亮）改挂这里——引擎刚画完小地图地形，
    /// 成就弹窗、按键显示和其他 HUD 都还没画，所以它们都在小地图上层，不会再从地形和边框中间穿过去。
    /// 0.11.4：去掉 `priority = 1000` 属性，恢复默认监听注册（和 0.11.1 及按键显示模组同一套格式），
    /// 避免部分客户端读不懂带优先级的 wasm 订阅记录而把整个模组拒载、导致小地图整块不显示。
    fn render_gui_post(&self, host: &dyn ClientHost, event: &mut RenderGuiPostEvent<'_>) {
        hud::draw(host, event.draw);
    }

    fn gui_render_post(&self, host: &dyn ClientHost, event: &mut GuiRenderPostEvent<'_>) {
        // 0.8.3：柱顶的标点名字（投影到屏幕后贴文字），留在最上层。
        beams::labels(host, event);
    }

    /// 0.8.2：标点的世界光柱（像信标那样竖在世界上，隔着山也看得见）。
    fn submit_custom_geometry(
        &self,
        host: &dyn ClientHost,
        event: &mut SubmitCustomGeometryEvent<'_>,
    ) {
        beams::submit(host, event);
    }

    fn screen_render_post(&self, host: &dyn ClientHost, event: &mut ScreenRenderPostEvent<'_>) {
        map::draw(host, event);
    }

    fn screen_key_pressed_pre(
        &self,
        host: &dyn ClientHost,
        event: &mut ScreenKeyPressedPreEvent<'_>,
    ) -> Flow {
        map::key_pressed(host, event)
    }

    fn screen_key_released_pre(&self,host:&dyn ClientHost,event:&mut ScreenKeyReleasedPreEvent<'_>)->Flow {
        map::key_released(host,event)
    }

    fn screen_mouse_button_pressed_pre(
        &self,
        host: &dyn ClientHost,
        event: &mut ScreenMouseButtonPressedPreEvent<'_>,
    ) -> Flow {
        map::mouse_pressed(host, event)
    }

    fn screen_mouse_button_released_pre(
        &self,
        host: &dyn ClientHost,
        event: &mut ScreenMouseButtonReleasedPreEvent<'_>,
    ) -> Flow {
        map::mouse_released(host, event)
    }

    fn screen_mouse_dragged_pre(
        &self,
        host: &dyn ClientHost,
        event: &mut ScreenMouseDraggedPreEvent<'_>,
    ) -> Flow {
        map::mouse_dragged(host, event)
    }

    fn screen_mouse_scrolled_pre(
        &self,
        host: &dyn ClientHost,
        event: &mut ScreenMouseScrolledPreEvent<'_>,
    ) -> Flow {
        map::mouse_scrolled(host, event)
    }

    fn screen_char_typed_pre(
        &self,
        host: &dyn ClientHost,
        event: &mut ScreenCharTypedPreEvent<'_>,
    ) -> Flow {
        map::char_typed(host, event)
    }

    fn touch_input(&self, host: &mut dyn ClientHost, event: &mut TouchInputEvent) -> Flow {
        hud::touch(host, event)
    }

    fn setting_changed(&self, host: &mut dyn ClientHost, _event: &mut SettingChangedEvent<'_>) {
        cfg::changed(host);
    }
}
