//! 设置快照。
//!
//! 十项设置都注册到 Options > Mods 页；渲染钩子只读这份快照，不直接问宿主。
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use mod_api::{ClientHost, Registrar, SettingSpec};

/// 本模组的 id，要和 `horizon-mod.toml` 的 `id` 一字不差。
pub(crate) const MOD_ID: &str = "nclr_minimap";

/// 小地图边长（GUI 像素）。引擎自己会夹在 16..256。
pub(crate) const SIZES: [f32; 6] = [64.0, 96.0, 128.0, 160.0, 192.0, 256.0];
/// 一格像素盖几个方块：越小越近。
/// 一格像素盖几个方块：0.6.7 起只留整数（半格采样会让缩略图抖）。
pub(crate) const ZOOMS: [f32; 3] = [1.0, 2.0, 4.0];
pub(crate) const FOOTSTEP_LENGTHS:[f64;4]=[32.,64.,128.,256.];

/// 顺序要和 `hud::corner_of` 一致：右上 / 左上 / 左下 / 右下。
pub(crate) const CORNERS: [&str; 4] = ["右上角", "左上角", "左下角", "右下角"];

/// 外框样式，和 Xaero's Minimap 的 FRAME 设置对齐。
/// 0 = 经典浮雕框（默认，4px 灰阶斜边）；1 = 彩色粗框（4px）；2 = 彩色细框（1px）；3 = 不画框。
pub(crate) const FRAMES: [&str; 4] = ["经典浮雕框（Xaero 默认）", "彩色粗框", "彩色细框", "不画框"];

#[derive(Clone, Copy)]
pub(crate) struct Cfg {
    /// 小地图总开关。
    pub(crate) map: bool,
    /// `SIZES` 的下标。
    pub(crate) size: usize,
    /// `ZOOMS` 的下标。
    pub(crate) zoom: usize,
    /// 地图跟着视角转。
    pub(crate) rotate: bool,
    /// 画成圆盘（Xaero 默认是方形，所以默认 false）。
    pub(crate) round: bool,
    /// `CORNERS` 的下标。
    pub(crate) corner: usize,
    /// 小地图下面那行坐标。
    pub(crate) coords: bool,
    /// 地图上画路点。
    pub(crate) waypoints: bool,
    /// 地图上画生物 / 玩家 / 上一次死亡点。
    pub(crate) mobs: bool,
    /// 点小地图展开大地图（触屏没有 M 键时靠它）。
    pub(crate) tap: bool,
    /// 小地图外框颜色（0xRRGGBB）：经典框不用它，彩色粗框/细框按它上色。
    pub(crate) frame: u32,
    /// `FRAMES` 的下标。
    pub(crate) frame_style: usize,
    /// 是否画外框。
    pub(crate) frame_on: bool,
    /// 坐标后面追加每帧耗时（调试用）。
    pub(crate) perf: bool,
    /// 标点的世界光柱（0.8.2）。
    pub(crate) beam: bool,
    /// 原版足迹：只显示近期真实移动，关闭立即清空。
    pub(crate) footsteps:bool,
    pub(crate) footstep_length:usize,
    /// World map archival recording policies, separate from live minimap.
    pub(crate) show_disabled_points:bool,
    pub(crate) record_new:bool,
    pub(crate) record_existing:bool,
}

static CFG: Mutex<Cfg> = Mutex::new(Cfg {
    map: true,
    // 0.8.8：默认边长从 128 收到 96（手机上 128 太占地方，96 盖 96 格够看）。
    size: 1,
    // 0.11.0：按 Xaero's Minimap 默认值——1 格/像素、方形、不旋转、经典浮雕框。
    zoom: 0,
    rotate: false,
    round: false,
    corner: 0,
    coords: true,
    waypoints: true,
    mobs: true,
    tap: true,
    // Xaero FRAME_COLOR 默认 index 9 = BLUE #5555FF。
    frame: 0x55_55_FF,
    frame_style: 0,
    frame_on: true,
    perf: false,
    beam: true,
    footsteps:true,
    footstep_length:2,
    show_disabled_points:true,
    record_new:true,
    record_existing:true,
});

static TICKS: AtomicU32 = AtomicU32::new(0);
pub(crate) fn set_mobs(host:&dyn ClientHost,enabled:bool)->bool{
    host.set_setting(MOD_ID,"mobs",if enabled{"true"}else{"false"});
    if host.setting_bool("mobs")!=Some(enabled){return false}
    lock(&CFG).mobs=enabled;true
}
pub(crate) fn toggle_footsteps(host:&dyn ClientHost)->bool{
    let enabled=!lock(&CFG).footsteps;
    // Host::set_setting takes &self; the touchscreen can persist the
    // toggle immediately without deferring a command or changing keybinds.
    host.set_setting(MOD_ID,"footsteps",if enabled{"true"}else{"false"});
    if host.setting_bool("footsteps")!=Some(enabled){return false}
    lock(&CFG).footsteps=enabled;
    if !enabled{crate::footsteps::reset();}
    true
}

pub(crate) fn toggle_disabled_list(host:&dyn ClientHost)->bool{
    let enabled=!lock(&CFG).show_disabled_points;
    host.set_setting(MOD_ID,"show_disabled_points",if enabled{"true"}else{"false"});
    if host.setting_bool("show_disabled_points")!=Some(enabled){return false}
    lock(&CFG).show_disabled_points=enabled;true
}

pub(crate) fn cfg() -> Cfg {
    *lock(&CFG)
}

/// 触屏把小地图甩到另一个角时，立即更新内存快照；同时会写入宿主设置。
pub(crate) fn set_corner(index: usize) {
    lock(&CFG).corner = index.min(CORNERS.len() - 1);
}

/// 进世界后的客户端 tick 数（0 = 不在世界里）。
pub(crate) fn ticks() -> u32 {
    TICKS.load(Ordering::Relaxed)
}

pub(crate) fn size_of(cfg: Cfg) -> f32 {
    SIZES[cfg.size.min(SIZES.len() - 1)]
}

pub(crate) fn footstep_length(cfg:Cfg)->f64{FOOTSTEP_LENGTHS[cfg.footstep_length.min(FOOTSTEP_LENGTHS.len()-1)]}

pub(crate) fn zoom_of(cfg: Cfg) -> f32 {
    ZOOMS[cfg.zoom.min(ZOOMS.len() - 1)]
}

fn lock<T>(mutex: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn register(r: &mut dyn Registrar) {
    let _ = r.register_setting(
        SettingSpec::toggle("map", "小地图（屏幕角落）", true).tooltip(
            "用游戏自带的那张地图画在屏幕角落：地形、水、明暗、刷新都是引擎自己做的，\
             只读客户端已经收到的区块，一个报文都不发，任何服务器都不会因此拒绝你。",
        ),
    );
    let _ = r.register_setting(
        SettingSpec::choice(
            "msize",
            "小地图大小",
            ["64", "96", "128", "160", "192", "256"]
                .iter()
                .map(|value| value.to_string()),
            1,
        )
        .tooltip("小地图的基础边长（GUI 像素）。游戏内也可以双指捏合临时调整，大小会自动保存。"),
    );
    let _ = r.register_setting(
        SettingSpec::choice(
            "zoom",
            "小地图缩放",
            ["1 格/像素（最近）", "2 格/像素", "4 格/像素（最远）"]
                .iter()
                .map(|value| value.to_string()),
            0,
        )
        .tooltip(
            "一个像素盖几个方块。只留整数档：半格一像素时引擎按像素重采样，\
             缩略图会一格一格往外抖。0.6.7 起 0.5 那档去掉了。",
        ),
    );
    let _ = r.register_setting(
        SettingSpec::toggle("spin", "小地图随视角旋转（开了会抖）", false).tooltip(
            "开：地图跟着你转、你永远朝上——但引擎是按像素重采样的，只要朝向不是正南北东西，\
             走路时每个像素换方块的时间点都不一样，整张缩略图就会一直抖（0.6.7 之前的默认行为）。\
             关：地图固定北在上，一格一格地走，画面完全稳定；朝向由中间的箭头表示。",
        ),
    );
    let _ = r.register_setting(
        SettingSpec::toggle("round", "小地图形状：开=圆框，关=方框（Xaero 默认方框）", false)
            .tooltip("开：圆盘小地图，外框沿圆周描一圈。关：方形小地图，外框是四条边（Xaero 默认）。"),
    );
    let _ = r.register_setting(
        SettingSpec::choice(
            "corner",
            "小地图贴哪个角",
            CORNERS.iter().map(|name| name.to_string()),
            0,
        )
        .tooltip("小地图贴屏幕的哪个角。也可以在游戏内按住小地图拖向目标角，松手后自动贴角。"),
    );
    let _ = r.register_setting(
        SettingSpec::toggle("coords", "小地图下面显示坐标", true)
            .tooltip("在小地图下面写一行 X Y Z。0.6.6 起只写坐标，不再带维度名。"),
    );
    let _ = r.register_setting(
        SettingSpec::choice(
            "framestyle",
            "小地图外框样式（Xaero 的 FRAME）",
            FRAMES.iter().map(|name| name.to_string()),
            0,
        )
        .tooltip(
            "经典浮雕框：Xaero 默认的 4 像素灰阶斜边方框（四角带斜接）；\
             彩色粗框：4 像素半透明彩色框；彩色细框：1 像素半透明彩色细线；不画框：只留地形。",
        ),
    );
    let _ = r.register_setting(
        SettingSpec::color("framecolor", "彩色框颜色（Xaero 默认蓝 #5555FF）", 0x5555FF)
            .tooltip("只在「彩色粗框 / 彩色细框」下生效，默认是 Xaero 的蓝紫色 #5555FF。经典浮雕框不读这个颜色。"),
    );
    let _ = r.register_setting(
        SettingSpec::toggle("perf", "坐标后面显示当前缩放", false).tooltip(
            "在小地图下面那行坐标后面追加当前每像素覆盖的方块数。\
             0.10.0 起地形由引擎绘制，不再统计模组侧采样矩形数。",
        ),
    );
    let _ = r.register_setting(
        SettingSpec::toggle("frameon", "显示小地图外框", true)
            .tooltip("关掉就不画外框，只留地形和路点。"),
    );
    let _ = r.register_setting(
        SettingSpec::toggle("wpshow", "地图上显示路点", true)
            .tooltip("关掉后路点只存不画：小地图和大地图上都不出现标记。"),
    );
    let _ = r.register_setting(
        SettingSpec::toggle("mobs", "地图上显示生物头像和玩家", true).tooltip(
            "使用原生附近实体快照，每 5 tick 限量刷新；常见生物显示原版贴图头像，玩家显示原版通用头像，未知类型保留彩色点。",
        ),
    );
    let _ = r.register_setting(
        SettingSpec::toggle("mtap", "点小地图展开大地图", true).tooltip(
            "打开后点一下角落的小地图就展开全屏地图，再点「关闭」或按 M、Esc 收起来。\
             触屏没有键盘，就靠这一下。",
        ),
    );
    // Xaero World Map b1.3 offers independent exploration and refresh toggles.
    let _=r.register_setting(SettingSpec::toggle("show_disabled_points","路点列表：显示已禁用标点",true).tooltip("只影响列表，不会在地图或世界光柱中重新显示禁用的标点。"));
    let _=r.register_setting(SettingSpec::toggle("record_new","世界地图：记录新区域",true).tooltip("关闭后，未记录的世界地图区域不再探索；已存地图仍可读取与缩放。仅影响世界地图记录，不关闭实时小地图。"));
    let _=r.register_setting(SettingSpec::toggle("record_existing","世界地图：刷新已记录区域",true).tooltip("关闭后，已记录的地图像素不会被主动更新。两个选项都关闭时只浏览已存地图，不删除任何存档。"));
    let _=r.register_setting(SettingSpec::toggle("footsteps","地图足迹（最近移动）",true).tooltip("只保留最后一段实际移动路线，并且最多保留五分钟。关闭立即清空，不上传、不保存轨迹。"));
    let _=r.register_setting(SettingSpec::choice("footstep_length","地图足迹长度",["32 格","64 格","128 格（默认）","256 格"].into_iter().map(str::to_owned),2).tooltip("按实际经过的路径距离截断旧白线，而不是按直线半径或地图缩放。"));
    let _ = r.register_setting(
        SettingSpec::toggle("beam", "标点的世界光柱", true).tooltip(
            "每个标点在世界上竖一根像信标那样的光柱（200 格高，越往上越淡），\
             隔着山也看得见，用来认家的方向。关掉就只在两张地图上画标记。",
        ),
    );
}

pub(crate) fn refresh(host: &mut dyn ClientHost) {
    let mut c = lock(&CFG);
    c.map = host.setting_bool("map").unwrap_or(true);
    c.size = host.setting_choice("msize").unwrap_or(1) as usize;
    c.zoom = host.setting_choice("zoom").unwrap_or(0) as usize;
    c.rotate = host.setting_bool("spin").unwrap_or(false);
    c.round = host.setting_bool("round").unwrap_or(false);
    c.frame_style = host.setting_choice("framestyle").unwrap_or(0) as usize;
    c.corner = host.setting_choice("corner").unwrap_or(0).min(3) as usize;
    c.coords = host.setting_bool("coords").unwrap_or(true);
    c.waypoints = host.setting_bool("wpshow").unwrap_or(true);
    c.mobs = host.setting_bool("mobs").unwrap_or(true);
    c.tap = host.setting_bool("mtap").unwrap_or(true);
    c.frame = host.setting_color("framecolor").unwrap_or(0x5555FF) & 0x00FF_FFFF;
    c.frame_on = host.setting_bool("frameon").unwrap_or(true);
    c.perf = host.setting_bool("perf").unwrap_or(false);
    c.beam = host.setting_bool("beam").unwrap_or(true);
    c.footsteps=host.setting_bool("footsteps").unwrap_or(true);
    c.footstep_length=host.setting_choice("footstep_length").unwrap_or(2).min(3)as usize;
    c.show_disabled_points=host.setting_bool("show_disabled_points").unwrap_or(true);
    c.record_new=host.setting_bool("record_new").unwrap_or(true);
    c.record_existing=host.setting_bool("record_existing").unwrap_or(true);
    let disabled=!c.footsteps;drop(c);if disabled{crate::footsteps::reset();}
}

/// 每个客户端 tick：不在世界里就归零，在就累加，并定期重读设置。
pub(crate) fn tick(host: &mut dyn ClientHost) {
    if !host.playing() {
        TICKS.store(0, Ordering::Relaxed);
        return;
    }
    let ticks = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
    if ticks == 1 || ticks % 20 == 0 {
        refresh(host);
    }
}

/// 选项页改了任何一项：立刻重读。
pub(crate) fn changed(host: &mut dyn ClientHost) {
    refresh(host);
}
