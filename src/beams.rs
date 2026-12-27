//! 标点的世界光柱：像信标柱一样从地面竖到天上，隔着地形也看得见（0.8.2）。
//!
//! 用 `submit_custom_geometry` 交两片互相垂直的竖直四边形（十字柱），
//! 不管从哪个方向看都有面正对镜头；每根柱子按高度分 8 段，越往上越透明，
//! 做出信标那种"往上散开"的效果。深度用 `ThroughWalls`：山挡住了也能看到家的方向。
use mod_api::{ClientHost, GuiRenderPostEvent, SubmitCustomGeometryEvent, WorldDepth, WorldQuad};

use crate::cfg;
use crate::waypoints;

/// 柱子多高（方块）。信标是 384，这里取 200：远处够醒目，又不至于满屏都是光。
const BEAM_HEIGHT: f64 = 200.0;
/// 柱子半宽（方块）。0.8.3：从 0.35 收到 0.06（整根 0.12 格宽），
/// 远处看就是一根细线，不再像一块方柱子挡视线。
const BEAM_HALF: f64 = 0.06;
/// 渐隐分段数：每段一个四边形，alpha 从下往上线性淡出。
const SEGMENTS: usize = 8;
/// 一次最多画几根柱子（防止标点太多把几何预算吃光）。
const MAX_BEAMS: usize = 16;
/// 横坐标超过这个距离就不画（方块）。
const MAX_RANGE: f64 = 1536.0;

pub(crate) fn submit(host: &dyn ClientHost, event: &mut SubmitCustomGeometryEvent<'_>) {
    let cfg = cfg::cfg();
    if !cfg.beam || !cfg.waypoints || !host.playing() || host.mod_screen().is_some() {
        return;
    }
    let Some(camera) = host.camera() else {
        return;
    };
    let dim = camera.dimension.as_str();
    let eye = event.view.camera;
    let mut quads: Vec<WorldQuad> = Vec::with_capacity(MAX_BEAMS * SEGMENTS * 2);
    for point in waypoints::in_dim(dim).iter().take(MAX_BEAMS) {
        // 只画和玩家同一维度的柱子，和信标一致。
        let (px, py, pz) = (point.pos[0], point.pos[1], point.pos[2]);
        if (px - eye[0]).abs() > MAX_RANGE || (pz - eye[2]).abs() > MAX_RANGE {
            continue;
        }
        let rgb = point.color & 0x00FF_FFFF;
        let seg_h = BEAM_HEIGHT / SEGMENTS as f64;
        for seg in 0..SEGMENTS {
            // 越往上越淡：最底下一段 alpha 0xC0，最顶上 0x18。
            let t = seg as f32 / SEGMENTS as f32;
            let alpha = (0xC0 as f32 * (1.0 - t) + 0x18 as f32 * t) as u32;
            let color = rgb | (alpha.min(0xFF) << 24);
            let y0 = py + seg as f64 * seg_h;
            let y1 = y0 + seg_h;
            // 面 A：立在 X 方向（法线朝 Z），面 B：立在 Z 方向（法线朝 X）。
            let a = [
                [px - BEAM_HALF, y1, pz],
                [px - BEAM_HALF, y0, pz],
                [px + BEAM_HALF, y0, pz],
                [px + BEAM_HALF, y1, pz],
            ];
            let b = [
                [px, y1, pz - BEAM_HALF],
                [px, y0, pz - BEAM_HALF],
                [px, y0, pz + BEAM_HALF],
                [px, y1, pz + BEAM_HALF],
            ];
            quads.push(WorldQuad::new(a, color, WorldDepth::ThroughWalls));
            quads.push(WorldQuad::new(b, color, WorldDepth::ThroughWalls));
        }
    }
    if quads.is_empty() {
        return;
    }
    // 一次交完；失败（预算满等）就当这一帧没画，不报错、不打断游戏。
    let _ = event.draw.quads(&quads);
}

/// 柱子上的名字（0.8.3）：3D 几何里没有画字的能力，改成把柱顶那个点
/// 用 `host.project` 投影到屏幕上，再在 GUI 层贴一行文字。
/// 只做投影 + 贴 16 条文字，每帧开销可以忽略。
pub(crate) fn labels(host: &dyn ClientHost, event: &mut GuiRenderPostEvent<'_>) {
    let cfg = cfg::cfg();
    if !cfg.beam
        || !cfg.waypoints
        || event.gui_hidden
        || !host.playing()
        || host.mod_screen().is_some()
    {
        return;
    }
    let Some(camera) = host.camera() else {
        return;
    };
    let points = waypoints::in_dim(camera.dimension.as_str());
    if points.is_empty() {
        return;
    }
    let screen = event.batch.size();
    let mut out: Vec<(f32, f32, String, u32)> = Vec::new();
    for point in points.iter().take(MAX_BEAMS) {
        if (point.pos[0] - camera.position[0]).abs() > MAX_RANGE
            || (point.pos[2] - camera.position[2]).abs() > MAX_RANGE
        {
            continue;
        }
        // 名字沿柱子从上往下找第一个落在屏幕里的高度：远处柱顶就在地平线附近，
        // 站在家旁边抬头才看得到顶，所以一路往下退到 6 格高。
        let mut spot: Option<(f32, f32)> = None;
        let mut fallback: Option<(f32, f32)> = None;
        for height in [BEAM_HEIGHT + 3.0, 140.0, 90.0, 50.0, 20.0, 6.0] {
            let Some(ndc) = host.project([point.pos[0], point.pos[1] + height, point.pos[2]])
            else {
                continue;
            };
            let px = (ndc[0] + 1.0) * 0.5 * screen[0];
            let py = (1.0 - ndc[1]) * 0.5 * screen[1];
            if !px.is_finite() || !py.is_finite() {
                continue;
            }
            if fallback.is_none() {
                fallback = Some((px, py));
            }
            if py >= 12.0 && py <= screen[1] - 16.0 {
                spot = Some((px, py));
                break;
            }
        }
        let Some((px, py)) = spot.or(fallback) else {
            continue;
        };
        // 略微出屏也画，贴边时裁一下位置就行，别让名字突然消失。
        if px < -screen[0] * 0.25
            || py < -screen[1] * 0.25
            || px > screen[0] * 1.25
            || py > screen[1] * 1.25
        {
            continue;
        }
        // 0.8.5：柱顶名字后面带上到玩家的水平距离，抬头看一眼就知道还有多远。
        let dx = point.pos[0] - camera.position[0];
        let dz = point.pos[2] - camera.position[2];
        let dist = (dx * dx + dz * dz).sqrt().round() as i64;
        let label = format!("{}  {} 格", point.name, dist);
        out.push((px, py, label, point.color & 0x00FF_FFFF));
    }
    if out.is_empty() {
        return;
    }
    let batch = &mut *event.batch;
    for (px, py, name, rgb) in out {
        let width = batch.text_width(&name);
        let bx = (px - width * 0.5).clamp(2.0, (screen[0] - width - 2.0).max(2.0));
        let by = (py - 5.0).clamp(2.0, (screen[1] - 12.0).max(2.0));
        // 半透明黑底垫一层，天空/雪地上都看得清；文字用标点自己的颜色。
        batch.fill([bx - 3.0, by - 1.0, width + 6.0, 11.0], 0x88_00_00_00);
        batch.text(&name, [bx, by + 1.0], 0xFF00_0000 | rgb, true);
    }
}
