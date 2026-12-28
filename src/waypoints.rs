//! 标点（原 mod 叫路点）：存在本模组自己的 config 里，小地图和大地图都画。
//!
//! 一个标点 = 名字 + 世界坐标 + 颜色 + 维度。0.17.0 起每个存档/服务器一个文件，
//! 在 `config/nclr_minimap/waypoints_<存档/服务器键>.txt`，一行一个：
//!
//! ```text
//! # 名字|x|y|z|颜色|维度
//! 路点 1|-331.50|68.00|41.50|FFFF5555|minecraft:overworld
//! ```
//!
//! 名字里出现 `|` 会把它换成 `_`（写的时候就换），所以读回来不用再转义。
//! 0.16.0 及以前的全局 `config/nclr_minimap/waypoints.txt` 会在升级后首次进入世界时
//! 自动迁到该存档自己的文件，随后删除旧文件，不再让所有存档共用一份标点。
//!
//! 0.6.0 起 Y 层级是有意义的：建标点时可以填任意一层（看地下矿洞时标那一层）。
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use mod_api::{ClientHost, ConfigPath};

/// 路点：只在自己那一维显示。
#[derive(Clone)]
pub(crate) struct Waypoint {
    pub(crate) name: String,
    pub(crate) pos: [f64; 3],
    /// 0xAARRGGBB。
    pub(crate) color: u32,
    /// `minecraft:overworld` 之类；空串表示"哪一维都显示"。
    pub(crate) dim: String,
    /// 0.14.0：Xaero 路点图标（0 首字母 / 1 星 / 2 心 / 3 旗帜 / 4 家 / 5 骷髅 / 6 菱形 / 7 十字）。
    pub(crate) icon: u8,
}

pub(crate) const ICON_NAMES: [&str; 8] = ["首字母", "星标", "爱心", "旗帜", "家", "骷髅", "菱形", "十字"];

static LIST: Mutex<Vec<Waypoint>> = Mutex::new(Vec::new());
/// 0.17.0：当前内存里的路点属于哪个存档/服务器（空串＝还没加载过）。
static ACTIVE_KEY: Mutex<String> = Mutex::new(String::new());
/// 加路点时轮流用的颜色。
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// 0.15.x 及以前的全局路点文件（所有存档共用，会串档）。0.17.0 起只在首次迁移时读一次。
const UI_PATH: &str = "nclr_minimap/waypoints.txt";

/// 0.17.0：每个存档/服务器一个路点文件，文件名由世界键（存档文件夹名 / 服务器地址）派生。
fn scoped_path(host: &dyn ClientHost) -> Option<ConfigPath> {
    let key = crate::map::compute_world_key(host);
    if key.is_empty() {
        return None;
    }
    let safe: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    ConfigPath::new(&format!("nclr_minimap/waypoints_{}.txt", safe)).ok()
}

fn parse_points(text: &str) -> Vec<Waypoint> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split('|');
        let (Some(name), Some(x), Some(y), Some(z)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (Ok(x), Ok(y), Ok(z)) = (x.parse::<f64>(), y.parse::<f64>(), z.parse::<f64>()) else {
            continue;
        };
        if !(x.is_finite() && y.is_finite() && z.is_finite()) {
            continue;
        }
        let color = parts
            .next()
            .and_then(|raw| u32::from_str_radix(raw.trim().trim_start_matches("0x"), 16).ok())
            .unwrap_or(COLORS[0]);
        let dim = parts.next().unwrap_or("").trim().to_string();
        let icon = parts
            .next()
            .and_then(|raw| raw.trim().parse::<u8>().ok())
            .unwrap_or(0)
            % ICON_NAMES.len() as u8;
        out.push(Waypoint {
            name: if name.trim().is_empty() {
                "标点".to_string()
            } else {
                name.trim().to_string()
            },
            pos: [x, y, z],
            color,
            dim,
            icon,
        });
    }
    out
}

fn render_points(list: &[Waypoint]) -> String {
    let mut text = String::from("# 名字|x|y|z|颜色|维度|图标(0-7)\n");
    for point in list.iter() {
        text.push_str(&format!(
            "{}|{:.2}|{:.2}|{:.2}|{:08X}|{}|{}\n",
            point.name.replace('|', "_"),
            point.pos[0],
            point.pos[1],
            point.pos[2],
            point.color,
            point.dim,
            point.icon
        ));
    }
    text
}

/// 路点颜色：8 个高饱和色，在灰绿的地形上也读得出来（和原 mod 的色板一致）。
pub(crate) const COLORS: [u32; 8] = [
    0xFF_FF_CC_33,
    0xFF_FF_55_55,
    0xFF_55_DD_55,
    0xFF_4C_8C_FF,
    0xFF_AA_77_FF,
    0xFF_FF_99_33,
    0xFF_33_CC_DD,
    0xFF_F0_F0_F0,
];

fn lock<T>(mutex: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 当前维度名（`minecraft:overworld` 这种），拿不到就空串。
///
/// `Host::dimension` 直接给名字（`crates/horizon-mod-vocab/src/host/config.rs:62`），
/// 不用自己去查维度键表。
fn dimension(host: &dyn ClientHost) -> String {
    host.dimension().to_string()
}

/// 0.17.0：核对当前存档/服务器的世界键；换了世界就立刻换读对应存档的路点文件。
/// 每次 tick 都可以调（键没变时只做一次字符串比较，不读盘）。
pub(crate) fn ensure(host: &dyn ClientHost) {
    let key = crate::map::compute_world_key(host);
    if key.is_empty() {
        return;
    }
    {
        let active = lock(&ACTIVE_KEY);
        if *active == key {
            return;
        }
    }
    let Some(path) = scoped_path(host) else {
        return;
    };
    let files = host.config_files();
    let list = match files.read(&path) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            parse_points(&text)
        }
        Err(_) => {
            // 这个存档还没有自己的路点文件：把 0.16.0 及以前的全局 waypoints.txt 迁进来一次。
            match ConfigPath::new(UI_PATH).ok().and_then(|p| files.read(&p).ok()) {
                Some(bytes) => {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    let migrated = parse_points(&text);
                    // 先写入当前存档自己的文件；写成功后才删掉全局旧文件，
                    // 这样别的存档不会继承，失败时也不会丢数据。
                    if files.write(&path, render_points(&migrated).as_bytes()).is_ok() {
                        if let Ok(old) = ConfigPath::new(UI_PATH) {
                            let _ = files.delete(&old);
                        }
                    }
                    migrated
                }
                None => Vec::new(),
            }
        }
    };
    {
        let mut list_guard = lock(&LIST);
        *list_guard = list;
        NEXT.store(list_guard.len() % COLORS.len(), Ordering::Relaxed);
    }
    {
        let mut active = lock(&ACTIVE_KEY);
        *active = key;
    }
}

fn save(host: &dyn ClientHost) {
    let Some(path) = scoped_path(host) else {
        return;
    };
    let list = lock(&LIST);
    let text = render_points(&list);
    let _ = host.config_files().write(&path, text.as_bytes());
}

/// 当前维度该显示的路点（角落小地图用）。
pub(crate) fn visible(host: &dyn ClientHost) -> Vec<Waypoint> {
    let dim = dimension(host);
    in_dim(&dim)
}

/// 某一维度该显示的路点：同名维度 + 没写维度的（大地图按标签页取）。
pub(crate) fn in_dim(dim: &str) -> Vec<Waypoint> {
    lock(&LIST)
        .iter()
        .filter(|point| point.dim.is_empty() || dim.is_empty() || point.dim == dim)
        .cloned()
        .collect()
}

/// 0.13.0：这个位置附近是否已经有自动死亡点（避免重复创建）。
pub(crate) fn has_death_near(dim: &str, x: f64, z: f64) -> bool {
    lock(&LIST).iter().any(|point| {
        point.dim == dim
            && point.name.starts_with("死亡点")
            && (point.pos[0] - x).abs() < 8.0
            && (point.pos[2] - z).abs() < 8.0
    })
}

/// 现在一共几个路点（给新路点起名、给默认色号）。
pub(crate) fn count() -> usize {
    lock(&LIST).len()
}

/// 下一个轮到用的颜色下标。
pub(crate) fn next_color() -> usize {
    NEXT.fetch_add(1, Ordering::Relaxed) % COLORS.len()
}

/// 记一个指定名字、坐标、颜色、维度的路点（命名对话框用）。
pub(crate) fn add_named(
    host: &dyn ClientHost,
    name: &str,
    pos: [f64; 3],
    color: u32,
    dim: &str,
) -> Option<String> {
    add_named_icon(host, name, pos, color, dim, 0)
}

/// 0.15.0：新建标点时直接指定图标（对话框里的 8 个图标按钮）。
pub(crate) fn add_named_icon(
    host: &dyn ClientHost,
    name: &str,
    pos: [f64; 3],
    color: u32,
    dim: &str,
    icon: u8,
) -> Option<String> {
    let clean: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(28)
        .collect();
    let base = if clean.trim().is_empty() {
        format!("标点 {}", count() + 1)
    } else {
        clean.trim().to_string()
    };
    // 重名就往后加编号，免得点面板选错。
    let mut name = base.clone();
    let mut suffix = 2;
    while lock(&LIST).iter().any(|point| point.name == name) {
        name = format!("{base} {suffix}");
        suffix += 1;
    }
    let point = Waypoint {
        name: name.clone(),
        pos,
        color,
        dim: dim.to_string(),
        icon: icon % ICON_NAMES.len() as u8,
    };
    lock(&LIST).push(point);
    save(host);
    Some(name)
}

/// 0.12.0：编辑已有标点（改名、改坐标、换色、换维度）。
pub(crate) fn update(
    host: &dyn ClientHost,
    old_name: &str,
    name: &str,
    pos: [f64; 3],
    color: u32,
    dim: &str,
    icon: u8,
) -> Option<String> {
    let clean: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(28)
        .collect();
    let base = if clean.trim().is_empty() {
        old_name.to_string()
    } else {
        clean.trim().to_string()
    };
    let mut list = lock(&LIST);
    let index = list.iter().position(|point| point.name == old_name)?;
    let mut final_name = base.clone();
    let mut suffix = 2;
    while list
        .iter()
        .enumerate()
        .any(|(i, point)| i != index && point.name == final_name)
    {
        final_name = format!("{base} {suffix}");
        suffix += 1;
    }
    let point = &mut list[index];
    point.name = final_name.clone();
    point.pos = pos;
    point.color = color;
    point.dim = dim.to_string();
    point.icon = icon % ICON_NAMES.len() as u8;
    drop(list);
    save(host);
    Some(final_name)
}

/// 0.14.0：轮换标点图标（Xaero 路点图标样式），返回新的图标编号。
pub(crate) fn cycle_icon(host: &dyn ClientHost, name: &str) -> Option<u8> {
    let icon = {
        let mut list = lock(&LIST);
        let point = list.iter_mut().find(|point| point.name == name)?;
        point.icon = (point.icon + 1) % ICON_NAMES.len() as u8;
        point.icon
    };
    save(host);
    Some(icon)
}

/// 在脚下记一个路点，返回它的名字（给聊天栏报用）。
pub(crate) fn add(host: &dyn ClientHost) -> Option<String> {
    let at = host.camera()?.position;
    let color = {
        let index = NEXT.fetch_add(1, Ordering::Relaxed);
        COLORS[index % COLORS.len()]
    };
    add_named(
        host,
        &format!("路点 {}", count() + 1),
        [at[0], at[1], at[2]],
        color,
        &dimension(host),
    )
}

/// 按名字找一个标点（点标点面板/徽标时开传送菜单用）。
pub(crate) fn find(name: &str) -> Option<Waypoint> {
    lock(&LIST)
        .iter()
        .find(|point| point.name == name)
        .cloned()
}

/// 按名字删一个，返回删掉的那个。
pub(crate) fn remove(host: &dyn ClientHost, name: &str) -> Option<Waypoint> {
    let mut list = lock(&LIST);
    let index = list.iter().position(|point| point.name == name)?;
    let gone = list.remove(index);
    drop(list);
    save(host);
    Some(gone)
}
