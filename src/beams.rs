//! World waypoint labels only. No custom 3D geometry or through-wall
//! light columns are submitted; the GUI projects the actual saved waypoint.
use mod_api::{ClientHost,GuiRenderPostEvent};
use crate::{cfg,waypoints};

const MAX_LABELS:usize=16;
const MAX_RANGE:f64=1536.0;
const LABEL_HEIGHT:f64=1.5;

pub(crate) fn labels(host: &dyn ClientHost, event: &mut GuiRenderPostEvent<'_>) {
    let cfg = cfg::cfg();
    if !cfg.world_labels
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
    let mut points = waypoints::visible(host);
    points.retain(|p|(p.pos[0]-camera.position[0]).abs()<=MAX_RANGE
        &&(p.pos[2]-camera.position[2]).abs()<=MAX_RANGE);
    let distance2=|p:&waypoints::Waypoint|{
        let dx=p.pos[0]-camera.position[0];let dz=p.pos[2]-camera.position[2];dx*dx+dz*dz
    };
    points.sort_unstable_by(|a,b|distance2(a).total_cmp(&distance2(b)));
    if points.is_empty() {
        return;
    }
    let screen = event.batch.size();
    let mut out: Vec<(f32, f32, String, u32)> = Vec::new();
    for point in points.iter().take(MAX_LABELS) {
        // Anchor at the actual waypoint, not the top of the former beam.
        let Some(ndc)=host.project([point.pos[0],point.pos[1]+LABEL_HEIGHT,point.pos[2]])else{continue};
        let px=(ndc[0]+1.0)*0.5*screen[0];
        let py=(1.0-ndc[1])*0.5*screen[1];
        if !px.is_finite()||!py.is_finite(){continue}
        // 略微出屏也画，贴边时裁一下位置就行，别让名字突然消失。
        if px < -screen[0] * 0.25
            || py < -screen[1] * 0.25
            || px > screen[0] * 1.25
            || py > screen[1] * 1.25
        {
            continue;
        }
        // Preserve the existing horizontal distance in blocks.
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
        // Text and its shadow only; no background rectangle or beam.
        batch.text(&name, [bx, by + 1.0], 0xFF00_0000 | rgb, true);
    }
}
