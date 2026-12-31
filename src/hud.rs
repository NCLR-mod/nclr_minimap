//! 角落小地图覆盖层。
//!
//! 0.10.0 起地形交给引擎的 `Hooks::minimap` 绘制（和 Xaero 移植版同一条链路）。
//! 0.11.0 起覆盖层按 Xaero's Minimap（Forge 26.3 / 26.6.5）原版默认外观还原：
//! - 方形 + 4px 经典浮雕框（四角斜接像素取自它的 minimap_frame.png），
//!   外框画在地图内侧（引擎把地图贴边只留 2px，画在外面会被屏幕裁掉）；
//! - 中心箭头用引擎自带的白色箭头（0.11.1 起不再叠加红箭头与方向字母）；
//!   随视角旋转时中心画黑底白十字准星（Xaero 默认 RADAR_MAIN_ENTITY=0）；
//! - 坐标行严格按 `x, y, z`（白字带阴影），过宽时拆成 `x, z` + `y` 两行；
//! - 路点：9px 高的彩色矩形 + 白色首字母（90% 不透明度）。
//!
//! 触屏手势保留：轻点开全屏地图、单指拖动换角、双指捏合改边长。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use mod_api::{
    ClientHost, ConfigPath, Corner, DrawContext, Flow, GuiDraw, TouchInputEvent,
};

use crate::cfg;
use crate::map;
use crate::waypoints;

/// 引擎小地图合成纹理的边长（见 horizon-client-render `minimap::SIZE`）。
const ENGINE_TEXTURE_PX: f64 = 128.0;
// Host minimap clamps its geometry to this range. Use the exact same
// effective size for every overlay and hit target, not the raw pinch size.
const ENGINE_MIN_SIZE:f32=16.0;
const ENGINE_MAX_SIZE:f32=256.0;

/// 最后一行坐标/路点文字用的纯白。
const WHITE: u32 = 0xFFFF_FFFF;

/// 最后一次绘制时记下的界面尺寸（GUI 像素）：触摸时把 0..1 的点换算回来。
static GUI: Mutex<[f32; 2]> = Mutex::new([0.0; 2]);

/// 双指捏合得到的边长倍率，乘在设置中的基础边长上。
static SIZE_SCALE: Mutex<f32> = Mutex::new(1.0);
static LAYOUT_LOADED: AtomicBool = AtomicBool::new(false);

/// 拖动过程中高亮的目标角；松手后清空。
static DRAG_CORNER: Mutex<Option<usize>> = Mutex::new(None);

/// `config/nclr_minimap/hud_layout.txt`：`角编号|边长倍率`。
const LAYOUT_PATH: &str = "nclr_minimap/hud_layout.txt";

fn lock<T>(mutex: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 读取上次保存的角和捏合大小。只在进世界后尝试一次，避免每帧读文件。
pub(crate) fn ensure_layout(host: &dyn ClientHost) {
    if LAYOUT_LOADED.swap(true, Ordering::Relaxed) {
        return;
    }
    let Ok(path) = ConfigPath::new(LAYOUT_PATH) else {
        return;
    };
    let Ok(bytes) = host.config_files().read(&path) else {
        return;
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return;
    };

    let mut parts = text.trim().split('|');
    if let Some(corner) = parts.next().and_then(|value| value.trim().parse::<usize>().ok()) {
        if corner < cfg::CORNERS.len() {
            cfg::set_corner(corner);
        }
    }
    if let Some(scale) = parts.next().and_then(|value| value.trim().parse::<f32>().ok()) {
        if scale.is_finite() && scale > 0.0 {
            *lock(&SIZE_SCALE) = bounded_scale(cfg::size_of(cfg::cfg()),scale);
        }
    }
}

fn save_layout(host: &dyn ClientHost) {
    let Ok(path) = ConfigPath::new(LAYOUT_PATH) else {
        return;
    };
    let cfg=cfg::cfg();
    let scale=bounded_scale(cfg::size_of(cfg),*lock(&SIZE_SCALE));
    *lock(&SIZE_SCALE)=scale;
    let line = format!("{}|{:.3}", cfg.corner, scale);
    let _ = host.config_files().write(&path, line.as_bytes());
}

fn bounded_scale(base:f32,scale:f32)->f32{
    let scale=if scale.is_finite()&&scale>0.0{scale}else{1.0};
    scale.clamp(ENGINE_MIN_SIZE/base,ENGINE_MAX_SIZE/base)
}
fn effective_size(base:f32,scale:f32)->f32{
    // Pixel-aligned shared size avoids fractional rounding differences.
    (base*bounded_scale(base,scale)).round().clamp(ENGINE_MIN_SIZE,ENGINE_MAX_SIZE)
}
/// The native minimap hook, frame, radar, waypoints, and touch hitbox all
/// share the same engine-limited final size.
pub(crate) fn size_now(cfg: cfg::Cfg) -> f32 {
    effective_size(cfg::size_of(cfg),*lock(&SIZE_SCALE))
}

/// 设置里的角序号 → 引擎的 `Corner`。
/// 顺序：右上角 / 左上角 / 左下角 / 右下角。
pub(crate) fn corner_of(index: usize) -> Corner {
    match index {
        1 => Corner::TopLeft,
        2 => Corner::BottomLeft,
        3 => Corner::BottomRight,
        _ => Corner::TopRight,
    }
}

/// 小地图贴角时的左上角。引擎贴边留 2 像素，这里与它保持一致。
fn origin(screen: [f32; 2], corner: Corner, size: f32) -> (f32, f32) {
    const MARGIN: f32 = 2.0;
    match corner {
        Corner::TopLeft => (MARGIN, MARGIN),
        Corner::TopRight => (screen[0] - MARGIN - size, MARGIN),
        Corner::BottomLeft => (MARGIN, screen[1] - MARGIN - size),
        Corner::BottomRight => (screen[0] - MARGIN - size, screen[1] - MARGIN - size),
    }
}

/// 根据手指当前位置判断目标角，编号顺序与设置一致。
fn corner_at(screen: [f32; 2], x: f32, y: f32) -> usize {
    let left = x < screen[0] * 0.5;
    let top = y < screen[1] * 0.5;
    match (top, left) {
        (true, true) => 1,
        (true, false) => 0,
        (false, true) => 2,
        (false, false) => 3,
    }
}

/// 世界坐标差（方块）→ 引擎 128px 地图纹理上的像素差。
fn project_texel(dx: f64, dz: f64, yaw: f32, rotate: bool) -> (f64, f64) {
    if !rotate {
        return (dx, dz);
    }
    let (s, c) = (yaw as f64).to_radians().sin_cos();
    (-dx * c - dz * s, dx * s - dz * c)
}

/// 0.11.2：改挂在 `render_gui_post`（紧跟引擎小地图地形之后、其余 HUD/toast/按键之前），
/// 这样外框、坐标、路点和地形在同一层，成就弹窗、按键显示、按钮都压在小地图上面。
/// F1 隐藏和 `render_gui_pre` 取消时宿主不会触发这个钩子，这里不用再查 gui_hidden。
pub(crate) fn draw(host: &dyn ClientHost, draw_ctx: &mut dyn DrawContext) {
    let screen = draw_ctx.size();
    *lock(&GUI) = screen;

    // 不在世界、开着容器/聊天/自己的大地图时，不画覆盖层，也不接管触摸。
    if !host.playing() || host.mod_screen().is_some() || host.screen_title().is_some() {
        return;
    }

    ensure_layout(host);
    let cfg = cfg::cfg();
    if !cfg.map {
        return;
    }

    let Some(camera) = host.camera() else {
        return;
    };

    let size = size_now(cfg);
    let bpp = cfg::zoom_of(cfg) as f64;
    // 引擎先在 128px 纹理上合成，再整体缩放到当前 HUD 边长；路点也要乘同一比例。
    let hud_scale = size as f64 / ENGINE_TEXTURE_PX;
    let round = cfg.round;
    let radius = size as f64 * 0.5 - 3.0;
    let (x, y) = origin(screen, corner_of(cfg.corner), size);
    let cx = x + size * 0.5;
    let cy = y + size * 0.5;
    let batch = &mut *draw_ctx;

    // 0.11.0：Xaero FRAME 样式。frameon 关掉时等价于「不画框」。
    let style = if cfg.frame_on {
        cfg.frame_style.min(cfg::FRAMES.len() - 1)
    } else {
        3
    };
    // 1) 坐标行（Xaero InfoDisplay 的 coords 条目：`x, y, z`，过宽拆 `x, z` / `y`）。
    draw_info(batch, cfg, screen, x, y, size, camera.position);
    if crate::profiles::needs_choice(host){let label="地图待确认";batch.fill([x+3.,y+3.,batch.text_width(label)+6.,13.],0xE0111111);batch.text(label,[x+6.,y+5.],0xFFFFD24A,true);}

    // 2) 路点：Xaero 小地图上是 9px 高彩色矩形 + 白字首字母（90% 不透明度）。
    if cfg.footsteps {
        if let Some(archive)=crate::map::cached_archive(host){
            crate::footsteps::draw(batch,&archive,&camera.dimension,(0,0),host.millis(),[x+4.,y+4.,size-8.,size-8.],round.then_some(([cx,cy],radius as f32)),|p|{
                let dx=(p[0]-camera.position[0])/bpp;let dz=(p[2]-camera.position[2])/bpp;
                let (tx,ty)=project_texel(dx,dz,camera.yaw,cfg.rotate);[cx+(tx*hud_scale)as f32,cy+(ty*hud_scale)as f32]
            });
        }
    }
    // Use the same coordinate transform as native terrain and waypoints.
    if cfg.mobs{
        let mut heads=Vec::new();let mut occupied:Vec<[f32;2]>=Vec::new();
        let icon_size=(size/18.).round().clamp(6.,10.) as i32;
        for marker in map::markers(host,&camera.dimension){
            if occupied.len()>=40{break}
            let (tx,ty)=project_texel((marker.x-camera.position[0])/bpp,(marker.z-camera.position[2])/bpp,camera.yaw,cfg.rotate);
            let point=[cx+(tx*hud_scale)as f32,cy+(ty*hud_scale)as f32];
            if (point[0]-cx).abs()<5.&&(point[1]-cy).abs()<5.{continue}
            let half=icon_size as f32/2.+2.;
            if !crate::radar::fits(point,[x+3.,y+3.,size-6.,size-6.],round,half){continue}
            if occupied.iter().any(|p|(p[0]-point[0]).abs()<icon_size as f32+1.&&(p[1]-point[1]).abs()<icon_size as f32+1.){continue}
            if let Some(icon)=marker.icon.as_ref(){crate::radar::push_icon(&mut heads,icon,point,icon_size,marker.color);}
            else{heads.push(GuiDraw::Fill{x0:point[0]as i32-1,y0:point[1]as i32-1,x1:point[0]as i32+2,y1:point[1]as i32+2,color:marker.color});}
            occupied.push(point);
        }
        if !heads.is_empty(){let _=batch.gui_paint(&heads);}
    }
    if cfg.waypoints {
        for point in waypoints::visible(host) {
            let dx = (point.pos[0] + 0.5 - camera.position[0]) / bpp;
            let dz = (point.pos[2] + 0.5 - camera.position[2]) / bpp;
            let (tx, ty) = project_texel(dx, dz, camera.yaw, cfg.rotate);
            let mx = tx * hud_scale;
            let my = ty * hud_scale;
            let px = cx + mx as f32;
            let py = cy + my as f32;

            if round && mx * mx + my * my > radius as f64 * radius as f64 {
                continue;
            }
            if px < x + 5.0 || py < y + 5.0 || px > x + size - 5.0 || py > y + size - 5.0 {
                continue;
            }
            waypoint_marker(batch, px, py, point.color, &point.name);
        }
    }

    // 3) 外框（画在地图内侧；Xaero 的原版是画在地图外面）。
    if style != 3 {
        let mut pins: Vec<GuiDraw> = Vec::with_capacity(96);
        match (style, round) {
            (0, false) => frame_classic_square(&mut pins, x, y, size),
            (0, true) => frame_classic_round(&mut pins, cx, cy, size * 0.5),
            (1, false) => {
                let color = 0x4D00_0000 | (cfg.frame & 0x00FF_FFFF);
                push_rect(&mut pins, x, y, size, 4.0, color);
                push_rect(&mut pins, x, y + size - 4.0, size, 4.0, color);
                push_rect(&mut pins, x, y, 4.0, size, color);
                push_rect(&mut pins, x + size - 4.0, y, 4.0, size, color);
            }
            (1, true) => {
                let color = 0x4D00_0000 | (cfg.frame & 0x00FF_FFFF);
                ring_solid(&mut pins, cx, cy, size * 0.5, 4.0, color);
            }
            (2, false) => {
                let color = 0x8000_0000 | (cfg.frame & 0x00FF_FFFF);
                push_rect(&mut pins, x, y, size, 1.0, color);
                push_rect(&mut pins, x, y + size - 1.0, size, 1.0, color);
                push_rect(&mut pins, x, y, 1.0, size, color);
                push_rect(&mut pins, x + size - 1.0, y, 1.0, size, color);
            }
            (2, true) => {
                let color = 0x8000_0000 | (cfg.frame & 0x00FF_FFFF);
                ring_solid(&mut pins, cx, cy, size * 0.5, 1.0, color);
            }
            _ => {}
        }
        if !pins.is_empty() {
            let _ = batch.gui_paint(&pins);
        }
    }

    // 4) 中心箭头用引擎自带的白色箭头；只有随视角旋转时才在中心画十字准星盖住它。
    if cfg.rotate {
        let mut pins: Vec<GuiDraw> = Vec::new();
        crosshair(&mut pins, cx, cy);
        if !pins.is_empty() {
            let _ = batch.gui_paint(&pins);
        }
    }

    // 拖动换位时，在目标角画一圈黄色提示框。
    if let Some(target) = *lock(&DRAG_CORNER) {
        let (tx, ty) = origin(screen, corner_of(target), size);
        highlight_frame(batch, tx, ty, size, round);
    }
}

// ───────────────────────────── 坐标信息行 ─────────────────────────────

/// Xaero InfoDisplayRenderer：地图中心在上半屏 → 文字在地图下方；否则在地图上方。
/// 每行居中、行距 10、白字带阴影；坐标过宽（>= 小地图边长）时拆成 `x, z` + `y`。
fn draw_info(
    batch: &mut dyn DrawContext,
    cfg: cfg::Cfg,
    screen: [f32; 2],
    x: f32,
    y: f32,
    size: f32,
    pos: [f64; 3],
) {
    if !cfg.coords && !cfg.perf {
        return;
    }
    let cx = x + size * 0.5;
    let mut lines: Vec<String> = Vec::new();
    if cfg.coords {
        let px = pos[0].floor() as i32;
        let py = pos[1].floor() as i32;
        let pz = pos[2].floor() as i32;
        let one = format!("{}, {}, {}", px, py, pz);
        if batch.text_width(&one) >= size {
            lines.push(format!("{}, {}", px, pz));
            lines.push(format!("{}", py));
        } else {
            lines.push(one);
        }
    }
    if cfg.perf {
        lines.push(format!("{:.0} 格/像素", cfg::zoom_of(cfg)));
    }
    if lines.is_empty() {
        return;
    }
    let under = y + size * 0.5 < screen[1] * 0.5;
    let mut ty = if under {
        y + size
    } else {
        y - 9.0 - 10.0 * (lines.len() as f32 - 1.0)
    };
    for line in &lines {
        let w = batch.text_width(line);
        batch.text(line, [(cx - w * 0.5).round(), ty.round()], WHITE, true);
        ty += 10.0;
    }
}

// ───────────────────────────── 路点标记 ─────────────────────────────

/// Xaero WaypointMapRenderer：纯色矩形，高 9px（drawY-4 .. +5），
/// 宽 9 + 2*addedFrame（首字母宽 > 8 时按一半向上取整加宽），
/// 白色首字母带阴影，默认 90% 不透明度。
fn waypoint_marker(batch: &mut dyn DrawContext, px: f32, py: f32, color: u32, name: &str) {
    let initials: String = name
        .trim()
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default();
    let iw = if initials.is_empty() {
        0.0
    } else {
        batch.text_width(&initials)
    };
    let added = if iw > 8.0 {
        ((iw - 8.0) * 0.5).ceil() as i32
    } else {
        0
    };
    let base_alpha = ((color >> 24) & 0xFF).max(1) as u32;
    let alpha = (base_alpha * 0xE6 / 0xFF) as u32; // 90%
    let rect_color = (alpha << 24) | (color & 0x00FF_FFFF);
    let fx = px.floor() as i32;
    let fy = py.floor() as i32;
    let x0 = fx - 4 - added;
    let x1 = fx + 5 + added;
    let y0 = fy - 4;
    let y1 = fy + 5;
    batch.fill(
        [x0 as f32, y0 as f32, (x1 - x0) as f32, (y1 - y0) as f32],
        rect_color,
    );
    if !initials.is_empty() {
        let tx = (fx as f32 + 1.0 - iw * 0.5).round();
        let ty = (fy as f32 - 3.0).round();
        batch.text(&initials, [tx, ty], (alpha << 24) | 0x00FF_FFFF, true);
    }
}

// ───────────────────────────── 外框 ─────────────────────────────

/// 经典浮雕框的 4 条边（生还者视角：上/左 外→内，下/右 内→外），像素取自
/// Xaero `xaerobetterpvp/gui/minimap_frame.png`。
const FRAME_TOP: [u8; 4] = [0, 147, 93, 16];
const FRAME_BOTTOM: [u8; 4] = [43, 126, 71, 0];
/// 4 个角的 4x4 斜接像素（行优先，取值同纹理）。
const CORNER_TL: [[u8; 4]; 4] = [
    [0, 0, 0, 0],
    [0, 206, 206, 171],
    [0, 171, 93, 93],
    [0, 171, 102, 16],
];
const CORNER_TR: [[u8; 4]; 4] = [
    [0, 0, 0, 0],
    [147, 147, 109, 0],
    [93, 112, 71, 0],
    [30, 126, 71, 0],
];
const CORNER_BL: [[u8; 4]; 4] = [
    [0, 147, 93, 30],
    [0, 147, 112, 126],
    [0, 109, 79, 71],
    [0, 0, 0, 0],
];
const CORNER_BR: [[u8; 4]; 4] = [
    [43, 126, 71, 0],
    [128, 126, 71, 0],
    [71, 74, 55, 0],
    [0, 0, 0, 0],
];

fn gray(v: u8) -> u32 {
    0xFF00_0000 | ((v as u32) << 16) | ((v as u32) << 8) | v as u32
}

fn push_fill(out: &mut Vec<GuiDraw>, x0: i32, y0: i32, x1: i32, y1: i32, color: u32) {
    if x1 > x0 && y1 > y0 {
        out.push(GuiDraw::Fill {
            x0,
            y0,
            x1,
            y1,
            color,
        });
    }
}

fn push_rect(out: &mut Vec<GuiDraw>, x: f32, y: f32, w: f32, h: f32, color: u32) {
    push_fill(
        out,
        x.round() as i32,
        y.round() as i32,
        (x + w).round() as i32,
        (y + h).round() as i32,
        color,
    );
}

fn frame_classic_square(out: &mut Vec<GuiDraw>, x: f32, y: f32, size: f32) {
    let x = x.round() as i32;
    let y = y.round() as i32;
    let s = size.round() as i32;
    let (i0, i1) = (4, s - 4);
    // 上下左右四条边（不含四个角）
    for row in 0..4 {
        push_fill(out, x + i0, y + row, x + i1, y + row + 1, gray(FRAME_TOP[row as usize]));
    }
    for col in 0..4 {
        push_fill(out, x + col, y + i0, x + col + 1, y + i1, gray(FRAME_TOP[col as usize]));
    }
    for i in 0..4 {
        let row = s - 4 + i;
        push_fill(out, x + i0, y + row, x + i1, y + row + 1, gray(FRAME_BOTTOM[i as usize]));
    }
    for i in 0..4 {
        let col = s - 4 + i;
        push_fill(out, x + col, y + i0, x + col + 1, y + i1, gray(FRAME_BOTTOM[i as usize]));
    }
    // 四个 4x4 角块，逐行把同色像素并成一条
    let corners: [(i32, i32, &[[u8; 4]; 4]); 4] = [
        (0, 0, &CORNER_TL),
        (s - 4, 0, &CORNER_TR),
        (0, s - 4, &CORNER_BL),
        (s - 4, s - 4, &CORNER_BR),
    ];
    for (ox, oy, mat) in corners {
        for row in 0..4 {
            let mut col = 0; // col 0..4
            while col < 4 {
                let c = mat[row as usize][col as usize];
                let start = col;
                col += 1;
                while col < 4 && mat[row as usize][col as usize] == c {
                    col += 1;
                }
                push_fill(
                    out,
                    x + ox + start as i32,
                    y + oy + row,
                    x + ox + col as i32,
                    y + oy + row + 1,
                    gray(c),
                );
            }
        }
    }
}

/// 圆形经典框：外→内 4px 环 [黑,147,93,16]（同 `minimap_frame.png` 圆环行 210..213）。
fn frame_classic_round(out: &mut Vec<GuiDraw>, cx: f32, cy: f32, r: f32) {
    let colors = [gray(0), gray(147), gray(93), gray(16)];
    let x0 = (cx - r).floor() as i32;
    let x1 = (cx + r).ceil() as i32;
    let y0 = (cy - r).floor() as i32;
    let y1 = (cy + r).ceil() as i32;
    for py in y0..y1 {
        let dy = py as f32 + 0.5 - cy;
        let mut run: Option<(i32, u8)> = None;
        for px in x0..x1 {
            let dx = px as f32 + 0.5 - cx;
            let d = (dx * dx + dy * dy).sqrt();
            let depth = r - d;
            let band = if (0.0..4.0).contains(&depth) {
                Some(depth as u8)
            } else {
                None
            };
            match (run, band) {
                (Some((_, b)), Some(nb)) if b == nb => {}
                (Some((start, b)), _) => {
                    push_fill(out, start, py, px, py + 1, colors[b as usize]);
                    run = band.map(|nb| (px, nb));
                }
                (None, Some(nb)) => run = Some((px, nb)),
                (None, None) => {}
            }
        }
        if let Some((start, b)) = run {
            push_fill(out, start, py, x1, py + 1, colors[b as usize]);
        }
    }
}

/// 等宽圆环（彩色粗框 / 细框的圆形版）。
fn ring_solid(out: &mut Vec<GuiDraw>, cx: f32, cy: f32, r: f32, thickness: f32, color: u32) {
    let ri = (r - thickness).max(0.0);
    for py in (cy - r).floor() as i32..(cy + r).ceil() as i32 {
        let dy = py as f32 + 0.5 - cy;
        if dy.abs() >= r {
            continue;
        }
        let xo = (r * r - dy * dy).sqrt();
        let xi = if dy.abs() < ri {
            (ri * ri - dy * dy).sqrt()
        } else {
            0.0
        };
        let l0 = (cx - xo).round() as i32;
        let l1 = (cx - xi).round() as i32;
        let r0 = (cx + xi).round() as i32;
        let r1 = (cx + xo).round() as i32;
        push_fill(out, l0, py, l1.max(l0 + 1), py + 1, color);
        push_fill(out, r0.min(r1 - 1), py, r1, py + 1, color);
    }
}

// ───────────────────────────── 中心准星 ─────────────────────────────

/// Xaero 随视角旋转时中心的十字准星（RADAR_MAIN_ENTITY=0）：黑底盖住引擎的白箭头，
/// 面上画白十字。
fn crosshair(out: &mut Vec<GuiDraw>, cx: f32, cy: f32) {
    let span = |c: f32, half: f32| ((c - half).floor() as i32, (c + half).ceil() as i32);
    // 黑底十字：横 12x4、竖 4x12
    let (hx0, hx1) = span(cx, 6.0);
    let (hy0, hy1) = span(cy, 2.0);
    push_fill(out, hx0, hy0, hx1, hy1, 0xFF00_0000);
    let (vx0, vx1) = span(cx, 2.0);
    let (vy0, vy1) = span(cy, 6.0);
    push_fill(out, vx0, vy0, vx1, vy1, 0xFF00_0000);
    // 白十字：横 10x2、竖 2x10
    let (hx0, hx1) = span(cx, 5.0);
    let (hy0, hy1) = span(cy, 1.0);
    push_fill(out, hx0, hy0, hx1, hy1, WHITE);
    let (vx0, vx1) = span(cx, 1.0);
    let (vy0, vy1) = span(cy, 5.0);
    push_fill(out, vx0, vy0, vx1, vy1, WHITE);
}

/// 拖动换位时的黄色目标框（不是 Xaero 的东西，保留本模组的触屏提示）。
fn highlight_frame(batch: &mut dyn DrawContext, x: f32, y: f32, size: f32, round: bool) {
    const THICK: f32 = 2.0;
    let color = 0xFFFF_D54A;
    if !round {
        batch.fill([x, y, size, THICK], color);
        batch.fill([x, y + size - THICK, size, THICK], color);
        batch.fill([x, y, THICK, size], color);
        batch.fill([x + size - THICK, y, THICK, size], color);
        return;
    }
    let mut pins: Vec<GuiDraw> = Vec::new();
    ring_solid(&mut pins, x + size * 0.5, y + size * 0.5, size * 0.5, THICK, color);
    let _ = batch.gui_paint(&pins);
}

struct Press {
    id: u64,
    start_x: f32,
    start_y: f32,
    moved: bool,
}

struct Pinch {
    a: u64,
    b: u64,
    dist0: f32,
    scale0: f32,
}

static PRESS: Mutex<Option<Press>> = Mutex::new(None);
static FINGERS: Mutex<Vec<(u64, f32, f32)>> = Mutex::new(Vec::new());
static PINCH: Mutex<Option<Pinch>> = Mutex::new(None);

/// 手指抖动容差：超过这个距离视为拖动，而不是轻点。
const TAP_SLOP: f32 = 14.0;

fn finger_distance(fingers: &[(u64, f32, f32)], a: u64, b: u64) -> Option<f32> {
    let fa = fingers.iter().find(|(id, _, _)| *id == a)?;
    let fb = fingers.iter().find(|(id, _, _)| *id == b)?;
    Some(((fa.1 - fb.1).powi(2) + (fa.2 - fb.2).powi(2)).sqrt())
}

fn reset_gestures() {
    *lock(&PRESS) = None;
    lock(&FINGERS).clear();
    *lock(&PINCH) = None;
    *lock(&DRAG_CORNER) = None;
}

/// 触屏手势：轻点开大地图、拖向其他角、双指捏合调整大小。
pub(crate) fn touch(host: &mut dyn ClientHost, event: &mut TouchInputEvent) -> Flow {
    if !host.playing() || host.mod_screen().is_some() || host.screen_title().is_some() {
        reset_gestures();
        return Flow::Continue;
    }

    ensure_layout(host);
    let cfg = cfg::cfg();
    if !cfg.map {
        reset_gestures();
        return Flow::Continue;
    }

    let screen = *lock(&GUI);
    if screen[0] <= 0.0 || screen[1] <= 0.0 {
        return Flow::Continue;
    }

    let size = size_now(cfg);
    let (x, y) = origin(screen, corner_of(cfg.corner), size);
    let px = event.point[0] * screen[0];
    let py = event.point[1] * screen[1];
    let inside = px >= x && py >= y && px <= x + size && py <= y + size;

    match event.phase {
        0 => {
            if !inside {
                return Flow::Continue;
            }

            let mut fingers = lock(&FINGERS);
            if !fingers.iter().any(|(id, _, _)| *id == event.id) {
                fingers.push((event.id, px, py));
            }

            if fingers.len() >= 2 {
                let (a, b) = (fingers[0].0, fingers[1].0);
                let dist0 = finger_distance(&fingers, a, b).unwrap_or(1.0).max(1.0);
                *lock(&PINCH) = Some(Pinch {
                    a,
                    b,
                    dist0,
                    scale0: size / cfg::size_of(cfg),
                });
                *lock(&PRESS) = None;
                *lock(&DRAG_CORNER) = None;
            } else {
                *lock(&PRESS) = Some(Press {
                    id: event.id,
                    start_x: px,
                    start_y: py,
                    moved: false,
                });
            }

            event.cancelled = true;
            Flow::Cancel
        }
        1 => {
            {
                let mut fingers = lock(&FINGERS);
                if let Some(finger) = fingers.iter_mut().find(|(id, _, _)| *id == event.id) {
                    finger.1 = px;
                    finger.2 = py;
                }
            }

            let pinching = {
                let mut pinch = lock(&PINCH);
                let fingers = lock(&FINGERS);
                if let Some(state) = pinch.as_mut() {
                    if state.a == event.id || state.b == event.id {
                        if let Some(distance) = finger_distance(&fingers, state.a, state.b) {
                            let next = state.scale0 * distance / state.dist0;
                            if next.is_finite() && next > 0.0 {
                                let bounded=bounded_scale(cfg::size_of(cfg),next);
                                *lock(&SIZE_SCALE)=bounded;
                                // Rebase at either limit: reverse direction
                                // immediately shrinks/grows instead of a dead zone.
                                if bounded!=next{
                                    state.scale0=bounded;
                                    state.dist0=distance.max(1.0);
                                }
                            }
                        }
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            if pinching {
                event.cancelled = true;
                return Flow::Cancel;
            }

            let mut press = lock(&PRESS);
            let Some(state) = press.as_mut() else {
                if lock(&FINGERS).iter().any(|(id,_,_)|*id==event.id){event.cancelled=true;return Flow::Cancel}
                return Flow::Continue;
            };
            if state.id != event.id {
                if lock(&FINGERS).iter().any(|(id,_,_)|*id==event.id){event.cancelled=true;return Flow::Cancel}
                return Flow::Continue;
            }

            let distance_sq =
                (px - state.start_x).powi(2) + (py - state.start_y).powi(2);
            if !state.moved && distance_sq > TAP_SLOP * TAP_SLOP {
                state.moved = true;
            }
            if state.moved {
                *lock(&DRAG_CORNER) = Some(corner_at(screen, px, py));
            }

            event.cancelled = true;
            Flow::Cancel
        }
        2 | 3 => {
            let (was_pinch,owned) = {
                let mut pinch = lock(&PINCH);
                let mine = pinch
                    .as_ref()
                    .is_some_and(|state| state.a == event.id || state.b == event.id);
                if mine {
                    *pinch = None;
                }
                let mut fingers=lock(&FINGERS);
                let owned=fingers.iter().any(|(id,_,_)|*id==event.id);
                fingers.retain(|(id, _, _)| *id != event.id);
                (mine,owned)
            };

            if was_pinch {
                // Remaining pinch fingers remain owned until their own up.
                *lock(&PRESS)=None;*lock(&DRAG_CORNER)=None;
                if event.phase == 2 {
                    save_layout(host);
                }
                event.cancelled = true;
                return Flow::Cancel;
            }

            // Never take another control's release or drop another finger's
            // captured press. A finger starting outside the map stays native.
            let state={
                let mut guard=lock(&PRESS);
                if guard.as_ref().is_some_and(|p|p.id==event.id){guard.take()}else{None}
            };
            let Some(state)=state else{
                if owned{event.cancelled=true;return Flow::Cancel}
                return Flow::Continue
            };

            if state.moved {
                let target = corner_at(screen, px, py);
                cfg::set_corner(target);
                // 同步到设置页；set_setting 不触发 changed，但会使类型化设置缓存失效。
                host.set_setting(cfg::MOD_ID, "corner", &target.to_string());
                save_layout(host);
            } else if event.phase == 2
                && cfg.tap
                && (px - state.start_x).powi(2) + (py - state.start_y).powi(2)
                    <= TAP_SLOP * TAP_SLOP
            {
                // 0.10.3：这里只记一笔，真正开屏幕在 client_tick_pre 里做。
                // 在触屏钩子里直接 mod_screen_open 会崩（屏幕栈不能在输入分发中途换）。
                map::request_open();
            }

            *lock(&DRAG_CORNER) = None;
            event.cancelled = true;
            Flow::Cancel
        }
        _ => Flow::Continue,
    }
}

#[cfg(test)]
mod size_tests{
    use super::*;
    #[test]fn map_and_overlay_share_native_size_limits(){
        for base in cfg::SIZES{
            assert_eq!(effective_size(base,100.0),256.0);
            assert_eq!(effective_size(base,0.001),16.0);
            assert_eq!(effective_size(base,f32::NAN),base);
            assert_eq!(effective_size(base,1.0),base);
            for size in [16.,64.,128.,256.]{
                let actual=effective_size(base,size/base);
                assert_eq!(actual,size);
                let screen=[800.,600.];
                for corner in [Corner::TopLeft,Corner::TopRight,Corner::BottomLeft,Corner::BottomRight]{
                    let (x,y)=origin(screen,corner,actual);
                    assert!(x>=2.&&y>=2.&&x+actual<=798.&&y+actual<=598.);
                }
            }
        }
    }
}
