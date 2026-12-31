//! 全屏世界地图（v0.5.0）。
//!
//! 版面照 Horizon 的 `minimap_worldmap_waypoints_reworked` 做：
//!
//! ```text
//! ┌────────┬──────────┬────────┬──────┐   ← 四页标签，选中的一页发绿
//! │ 玩家   │ 主世界   │ 下界   │ 末地 │
//! ├────────┴──────────┴────────┴──────┤
//! │ X-Z-        Z-        X+Z-        │   ← 八向方位标
//! │                                   │
//! │        地形（只画采到过的列）      │   ← 没采到的地方露出压暗的世界
//! │  X-          ⊕ 玩家         X+    │
//! │                                   │
//! │ X-Z+       Z+        X+Z+         │
//! ├───────────────────────────────────┤
//! │ 主世界: X .. Y .. Z ..  下界: X .. Z ..  │
//! │ ❖ 风蚀山地                                   │
//! └───────────────────────────────────┘
//! ```
//!
//! 地形还是 Xaero 那套：`client_surface_heights(WorldSurface)` 拿顶面，往下三格找第一个
//! `map_color` 非 0 的方块，读原版 62 色地图色表，北/西邻列高差 + 列坐标哈希做明暗。
//!
//! 0.5.0 解决三件事：
//!
//! 1. **不再一拖就重采**：采样点钉在世界坐标的整数倍上（网格下标 × 间距），平移时
//!    只有新露出来的边缘是缺的。0.4.0 的采样点跟着视野中心走，手指一拖整屏的采样点
//!    都变了，等于每拖一下重新采一遍。
//! 2. **缩放不用重采**：每个采样间距一层缓存（`DimCache::levels`），缩小时直接从
//!    细的那层临时绘制，真实采样各层独立记录。
//! 3. **不再超时被杀**：引擎给每次 hook 100ms（`epoch deadline`），0.4.0 拖动时
//!    每帧重排整屏队列 + 重画几万个矩形 + 问上千列，直接超预算把模组组停掉。
//!    这一版队列只在视野挪了 1/4 屏时才重排、不排序（按圈往外生成），
//!    明暗在写入时就算好（画的时候只查一次表），每帧的宿主调用有硬上限。
//!
//! 0.4.0 的性能改动都保留：负缓存（探过没东西的列不再每帧重问）、地图色按方块状态
//! 记忆、地形批次缓存 + 同行同色合并、进度百分比。
//!
//! 三个维度各有一份缓存（换维度不清）：当前维度继续采样，另外两个维度显示上一次的记录，
//! 所以在下界也能看见主世界的图，跟原 mod 一样。
#[path = "map_export.rs"]
mod export;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use mod_api::client::widgets::{Button, Outcome, TextField, WidgetId, Widgets};
use mod_api::{
    BlockState, BlockStates, ChunkDeltaCursor, ClientHost, ConfigFiles, ConfigFileError, ConfigPath, DrawContext, Flow, GuiDraw, Heightmap, Identifier, LightLayer,
    HostBlockStates, LevelRef, ScreenCharTypedPreEvent, ScreenKeyPressedPreEvent, ScreenKeyReleasedPreEvent,
    ScreenMouseButtonPressedPreEvent, ScreenMouseButtonReleasedPreEvent,
    ScreenMouseDraggedPreEvent, ScreenMouseScrolledPreEvent, ScreenRenderPostEvent, Text,
};

use crate::cfg;
use crate::waypoints;
use crate::waypoint_coords as wc;

/// 本模组那张屏幕的 id。`host.mod_screen()` 报的就是它。
pub(crate) const MAP_SCREEN: &str = "nclr_minimap:map";

/// 一帧最多补几列（要过宿主边界的）。
///
/// 0.6.1：448 → 128。0.6.0 的日志里，第 227 行是
/// `wasm mod libnclr_minimap.so stopped its group: ... epoch deadline: the call ran past
/// its budget of 100 ticks (about 100 ms)`，后面跟 wasm trap: interrupt ——
/// 就是"世界地图加载更大区域"时一帧问了太多列（448 列 × 每列最多 3 次 block_state
/// ≈ 一千八百次宿主调用），把引擎给的 100ms 一次性吃穿，整个模组组被停掉。
/// 除了把这个数字降下来，下面还加了按时间分批（`SCAN_CHUNK` / `SCAN_MS`）兜底。
/// 0.8.2：256 → 128。0.8.1 的日志里又在拖动地图时撞穿了同一条 100ms 线，
/// 一帧问的列数直接减半。
// 0.27.11 uses the native batch map-colour API instead of per-column block RPCs.
const SCAN_PER_FRAME: usize = 512;
const CAVE_SCAN_PER_FRAME:usize=64;
/// 单帧最多检查多少个待采样格，实际宿主查询另有限额。
const PENDING_PER_FRAME: usize = 2048;
/// 队列重排的那一帧少问宿主一点，别把 100ms 的预算吃满。
const SCAN_ON_REBUILD: usize = 96;
/// 问宿主时一批多少列：批与批之间看一次 `host.millis()`，超时就把剩下的留到下一帧。
const SCAN_CHUNK: usize = 128;
/// 一帧里问宿主最多花多少毫秒。引擎只给 100ms，这里只用 5ms
/// （0.8.2 从 8 降回来：拖动时还要留预算给重排和贴图，铺满慢一点没关系）。
const SCAN_MS: u64 = 8;
const CAVE_SCAN_MS:u64=5;
/// 区块没加载的列：每这么多帧再试一批。
const RETRY_EVERY: u64 = 20;
/// 每次试多少列。
const RETRY_PER_ROUND: usize = 32;
/// `missing` 最多记多少列（超了就不记了，等视野变了重新排队）。
const MISSING_CAP: usize = 20_000;
/// 加载中，地形批次最多隔这么多帧重排一次。
const TERRAIN_REFRESH: u64 = 6;
/// 一层最多存多少格（超了整层作废重来，免得 wasm 内存越用越大）。
/// 0.7.1：8 万 → 26 万，跟上 15 万格一屏 + 走动留下的余量。
const MAX_CELLS_PER_LEVEL: usize = 180_000;
/// Shared memory budget across all dimensions; evict only durable regions.
const MAX_RAM_CELLS:usize=360_000;
/// 一个维度最多留几层（不同缩放 / 不同 Y 层）。超了按"最久没用"淘汰。
/// 0.6.4：4 → 2（现在不能缩放、也没有 Y 层切片，两层够用了）。
const MAX_LEVELS: usize = 4;
/// 一次生物点扫描最多看多少个实体（实体多的地方不限会超时）。
const MARKER_SCAN_CAP: usize = 256;
/// 一列最多往下探几格找第一个有颜色的方块（地表）。
const PROBE: i32 = 3;
/// 有天花板的维度（下界）：从玩家脚上皮往上几格开始往下扫。
const CAVE_ABOVE: i32 = 3;
/// 有天花板的维度：往下最多扫多少格。扫不到就留空（洞穴里本来就是黑的）。
const CAVE_DEPTH: i32 = 12;
/// Explicit floor projection, distinct from legacy surface and exact slices.
const CAVE_FLOOR: u8 = 2;
/// A bounded 16-block vertical window around the selected height. The
/// client reads the entire batch of positions using one native call.
const CAVE_FLOOR_SCAN: usize = 32;
const CAVE_FLOOR_FRAME:usize=128;
const CAVE_FLOOR_MS:u64=8;
const CAVE_REPAIR_SCAN:usize=8;
/// 洞穴带的高度挪了多少格才把"探空"的格子作废重探。
const CAVE_SHIFT: i32 = 4;
/// Y 层的可调范围（主世界 -64..320，下界 0..128，末地 0..256）。
const MIN_LAYER_Y: i32 = -64;
const MAX_LAYER_Y: i32 = 320;
/// 一屏最多画多少个格子：屏幕越大格子越粗。
/// 0.7.1：3.6 万 → 15 万。3.6 万时一格是 6 GUI 像素，15 万时一格 3 像素，
/// 一屏铺 398×278 ≈ 11 万格，同样的覆盖范围里地形细节再翻一倍（0.6.x 的四倍）。
/// 填充仍然按 SCAN_MS 分批走，一帧只花十几毫秒，铺满大约十秒。
const MAX_CELLS: f32 = 48_000.0;
const MAX_LIVE_CHUNK_RADIUS:i32=4;
/// 一个 GUI 像素盖几个方块。0.12.0 起滚轮 / ± 按钮 / 键盘可自由缩放。
const DEFAULT_SCALE: f64 = 1.0;
/// 世界地图缩放范围：越小越近，越大越远（和 Xaero 一样可缩很远）。
const MIN_SCALE: f64 = 0.25;
const MAX_SCALE: f64 = 64.0;
/// 顶部四页标签：玩家（当前维度跟随）、主世界、下界、末地。
const MAP_TABS: [(&str, &str); 4] = [
    ("玩家", ""),
    ("主世界", "minecraft:overworld"),
    ("下界", "minecraft:the_nether"),
    ("末地", "minecraft:the_end"),
];

/// 0.13.0：地图着色模式（Xaero 世界地图的着色切换）。
const COLOR_MODES: [&str; 4] = ["标准", "高度", "群系", "光照"];
/// 持久化地图缓存：只存地表层（mode 0）的有色格，限制总量避免超大文件。
const CACHE_MAGIC: &[u8; 8] = b"NCLRMAP2";
const CACHE_CELL_CAP: usize = 120_000;
// Independent disk regions retain explored terrain beyond the RAM cache.
const TILE_EDGE:i32=64;
const TILE_MAGIC:&[u8;8]=b"NCLRTIL1";
const TILE_CELLS:usize=(TILE_EDGE*TILE_EDGE) as usize;
// Disk is authoritative; keep a bounded RAM working set and restore a few
// complete regions before asking the world for new samples.
const RESTORE_REGIONS_PER_FRAME:usize=4;
const RESTORE_MS:u64=6;
const FLUSH_INTERVAL:u32=20;
// Recording shares the tick with chunk generation and rendering.
// Permit only one small native batch per tick; its timing is host-dependent.
const BACKGROUND_COLUMNS:usize=16;
const BACKGROUND_CAVE_COLUMNS:usize=8;
const MAP_RESTORE_MS:u64=150;
const MAP_BUILD_CHUNKS:usize=12;
const MAP_BUILD_MS:u64=2;



const TEXT: u32 = 0xFFFF_FFFF;
const TEXT_DIM: u32 = 0xFFB8_C0C8;
const GOLD: u32 = 0xFFFF_D24A;
const LAVENDER: u32 = 0xFFC9_A7FF;
const LOD_RED: u32 = 0xFFE0_3232;

const BAR_BG: u32 = 0xE6_0B_0F_12;
const PANEL_BG: u32 = 0xF0_14_1A_20;
const PANEL_LINE: u32 = 0xFF_39_46_5A;
const MENU_BG: u32 = 0xF2_1B_22_2B;

/// 右键菜单的条目（0.14.0：新增"分享坐标到聊天栏"，像 Xaero 一样把坐标发给队友）。
const MENU_ITEMS: [&str; 7] = [
    "区块与区域信息",
    "创建标点",
    "创建临时标点 (+)",
    "传送到对应维度",
    "传送到这里",
    "分享坐标到聊天栏",
    "选择区块范围（触屏拖动）",
];
const MENU_ACTIONS: [u8; 7] = [0, 1, 13, 2, 3, 7, 9];

/// 0.11.3：点已有标点（面板行或地图徽标）弹的小菜单——可传送、编辑、换图标、分享、删除。
const MENU_ITEMS_WAYPOINT: [&str; 8] = [
    "定位到标点（不传送）",
    "传送到这里",
    "传送到对应维度",
    "编辑标点",
    "切换标点图标",
    "分享标点到聊天栏",
    "禁用标点",
    "删除标点",
];
const MENU_ACTIONS_WAYPOINT: [u8; 8] = [8, 3, 2, 5, 6, 7, 12, 4];
const MENU_ITEMS_TEMPORARY:[&str;9]=["定位到标点（不传送）","传送到这里","传送到对应维度","编辑标点","切换标点图标","分享标点到聊天栏","禁用标点","保存为永久标点","删除临时标点"];
const MENU_ACTIONS_TEMPORARY:[u8;9]=[8,3,2,5,6,7,12,14,4];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Cell {
    /// 有颜色的那一格的高度。
    y: i32,
    /// 顶面高度。
    top: i32,
    /// 地图色；0 可以是未知/无色，也可以是实际确认的空格。
    color: u32,
    confirmed_empty:bool,
    /// 已经算好明暗的最终颜色：画的时候直接用，不用每帧再查两次邻格。
    shaded: u32,
    /// 0.13.0：群系配色（群系模式用）。
    biome: u32,
    /// 0.13.0：存档/采样时拿到的天空光、方块光（0..15，光照模式用）。
    sky_light: u8,
    block_light: u8,
}
// Old tile/checkpoint rows always write light in 0..15 and never persist
// a zero colour. Reserve one otherwise-unused light byte for a real void.
// The row size, magic and all coloured records remain byte-compatible;
// old readers skip zero-colour rows rather than treating void as terrain.
const CONFIRMED_EMPTY_LIGHT:u8=0x80;
impl Cell {
    fn empty_at(y:i32)->Self{Self{y,top:y,confirmed_empty:true,..Self::default()}}
    fn recorded(&self)->bool{self.color!=0||self.confirmed_empty}
    fn disk_sky(&self)->u8{if self.confirmed_empty&&self.color==0{CONFIRMED_EMPTY_LIGHT}else{self.sky_light.min(15)}}
    fn decode_sky(&mut self,sky:u8,allow_empty:bool){
        self.confirmed_empty=allow_empty&&self.color==0&&sky==CONFIRMED_EMPTY_LIGHT;
        self.sky_light=if self.confirmed_empty{0}else{sky.min(15)};
    }
}

// Sparse exploration is cheap; sufficiently populated chunks become
// contiguous fixed-size arrays. Disk records remain byte-for-byte compatible.
#[derive(Default)]
struct CellStore{
    chunks:HashMap<(i32,i32),CellChunk>,
    len:usize,
}
enum CellChunk{
    Sparse(Vec<(u8,Cell)>),
    Dense(Box<[Option<Cell>]>),
}
impl Default for CellChunk{fn default()->Self{Self::Sparse(Vec::new())}}
impl CellChunk{
    fn get(&self,i:u8)->Option<&Cell>{
        match self{Self::Sparse(v)=>v.binary_search_by_key(&i,|(n,_)|*n).ok().map(|at|&v[at].1),Self::Dense(v)=>v[i as usize].as_ref()}
    }
    fn get_mut(&mut self,i:u8)->Option<&mut Cell>{
        match self{Self::Sparse(v)=>{let at=v.binary_search_by_key(&i,|(n,_)|*n).ok()?;Some(&mut v[at].1)},Self::Dense(v)=>v[i as usize].as_mut()}
    }
    fn insert(&mut self,i:u8,c:Cell)->Option<Cell>{
        if let Some(old)=self.get_mut(i){return Some(std::mem::replace(old,c))}
        match self{
            Self::Sparse(v)=>{
                let at=v.binary_search_by_key(&i,|(n,_)|*n).unwrap_err();
                v.insert(at,(i,c));
                if v.len()>=160{
                    let mut dense=vec![None;256].into_boxed_slice();
                    for &(n,c) in v.iter(){dense[n as usize]=Some(c);}
                    *self=Self::Dense(dense);
                }
            }
            Self::Dense(v)=>v[i as usize]=Some(c),
        }
        None
    }
    fn len(&self)->usize{
        match self{Self::Sparse(v)=>v.len(),Self::Dense(v)=>v.iter().filter(|c|c.is_some()).count()}
    }
    fn iter(&self)->impl Iterator<Item=(u8,&Cell)>{
        let (s,d):(Option<&[(u8,Cell)]>,Option<&[Option<Cell>]>)=match self{Self::Sparse(v)=>(Some(v.as_slice()),None),Self::Dense(v)=>(None,Some(v.as_ref()))};
        s.into_iter().flatten().map(|(i,c)|(*i,c)).chain(
            d.into_iter().flat_map(|v|v.iter().enumerate().filter_map(|(i,c)|c.as_ref().map(|c|(i as u8,c)))))
    }
    fn retain(&mut self,mut keep:impl FnMut(u8,&mut Cell)->bool)->usize{
        match self{
            Self::Sparse(v)=>{v.retain_mut(|(i,c)|keep(*i,c));v.len()}
            Self::Dense(v)=>{
                let mut n=0;
                for (i,c) in v.iter_mut().enumerate(){
                    if let Some(value)=c.as_mut(){
                        if keep(i as u8,value){n+=1;}else{*c=None;}
                    }
                }
                // Avoid retaining a 256-slot array for a few remaining cells.
                if n<96{
                    let sparse=v.iter().enumerate().filter_map(|(i,c)|c.map(|c|(i as u8,c))).collect();
                    *self=Self::Sparse(sparse);
                }
                n
            }
        }
    }
}
fn cell_address(k:(i32,i32))->((i32,i32),u8){
    ((k.0.div_euclid(16),k.1.div_euclid(16)),(k.1.rem_euclid(16)*16+k.0.rem_euclid(16))as u8)
}
fn cell_position(chunk:(i32,i32),i:u8)->(i32,i32){
    (chunk.0*16+i32::from(i%16),chunk.1*16+i32::from(i/16))
}
impl CellStore{
    fn len(&self)->usize{self.len}
    fn is_empty(&self)->bool{self.len==0}
    fn get(&self,k:&(i32,i32))->Option<&Cell>{let(c,i)=cell_address(*k);self.chunks.get(&c)?.get(i)}
    fn get_mut(&mut self,k:&(i32,i32))->Option<&mut Cell>{let(c,i)=cell_address(*k);self.chunks.get_mut(&c)?.get_mut(i)}
    fn contains_key(&self,k:&(i32,i32))->bool{self.get(k).is_some()}
    fn insert(&mut self,k:(i32,i32),cell:Cell)->Option<Cell>{
        let(c,i)=cell_address(k);let old=self.chunks.entry(c).or_default().insert(i,cell);
        if old.is_none(){self.len+=1;}old
    }
    fn iter(&self)->impl Iterator<Item=((i32,i32),&Cell)>{
        self.chunks.iter().flat_map(|(&chunk,v)|v.iter().map(move |(i,c)|(cell_position(chunk,i),c)))
    }
    fn keys(&self)->impl Iterator<Item=(i32,i32)>+'_ {self.iter().map(|(k,_)|k)}
    fn tile_counts(&self)->HashMap<(i32,i32),usize>{
        let mut counts=HashMap::new();
        for (&chunk,v) in &self.chunks{
            let tile=(chunk.0.div_euclid(TILE_EDGE/16),chunk.1.div_euclid(TILE_EDGE/16));
            *counts.entry(tile).or_default()+=v.len();
        }
        counts
    }
    fn evict_tiles(&mut self,remove:&HashSet<(i32,i32)>,dirty:&HashSet<(i32,i32)>){
        let mut removed=0;
        self.chunks.retain(|&chunk,v|{
            let tile=(chunk.0.div_euclid(TILE_EDGE/16),chunk.1.div_euclid(TILE_EDGE/16));
            let keep=!remove.contains(&tile)||dirty.contains(&tile);
            if !keep{removed+=v.len();}keep
        });
        self.len=self.len.saturating_sub(removed);
    }
    fn retain(&mut self,mut keep:impl FnMut(&(i32,i32),&mut Cell)->bool){
        let mut len=0;
        self.chunks.retain(|&chunk,v|{
            let n=v.retain(|i,c|keep(&cell_position(chunk,i),c));len+=n;n!=0
        });
        self.len=len;
    }
}
impl std::ops::Index<&(i32,i32)> for CellStore{
    type Output=Cell;
    fn index(&self,k:&(i32,i32))->&Cell{self.get(k).expect("missing map cell")}
}
#[test]fn compact_cells_promote_retain_and_preserve_negative_positions(){
    let mut s=CellStore::default();
    for z in -16..0{for x in -16..0{
        s.insert((x,z),Cell{color:0xff123456,..Cell::default()});
    }}
    assert!(matches!(s.chunks.get(&(-1,-1)),Some(CellChunk::Dense(_))));
    assert_eq!(s.len(),256);assert_eq!(s.keys().count(),256);
    assert_eq!(s[&(-16,-16)].color,0xff123456);
    s.get_mut(&(-1,-1)).unwrap().color=0xffabcdef;
    s.retain(|&k,_|k==(-1,-1));
    assert_eq!(s.len(),1);assert_eq!(s[&(-1,-1)].color,0xffabcdef);
    assert!(matches!(s.chunks.get(&(-1,-1)),Some(CellChunk::Sparse(_))));
    s.retain(|_,_|false);assert!(s.chunks.is_empty()&&s.is_empty());
}
#[derive(Clone)]
pub(crate) struct Marker {
    pub(crate) x: f64,
    pub(crate) z: f64,
    pub(crate) color: u32,
    pub(crate) icon:Option<crate::radar::Icon>,
    /// 0 敌对 / 1 玩家 / 2 被动 / 3 掉落物 / 4 死亡点。
    pub(crate) kind: u8,
    /// 0.14.0：悬停显示的名称（玩家 / 僵尸 / 掉落物 / 死亡点…）。
    label: String,
}

/// 一个采样间距（几格采一列）下的缓存。
///
/// 格子键是**网格下标**，世界坐标 = 下标 × 间距。采样点钉在世界坐标的整数倍上，
/// 所以平移地图不会让已经采过的列失效——0.4.0 的采样点跟着视野中心走，
/// 手指一拖整屏的采样点全变了，等于每拖一下都要重新采一遍。
static LEVEL_GENERATION:AtomicU32=AtomicU32::new(1);
// Only queue chunks actually occupied by the player. Preserve unfinished
// work while it is nearby; a new visit gets its first batch promptly.
#[derive(Default)]
struct BackgroundQueue {
    pending: VecDeque<((i32,i32),usize)>,
    batch:usize,
}
impl BackgroundQueue {
    fn retain_near(&mut self,center:(i32,i32),radius:i32){
        self.pending.retain(|(c,_)|c.0.abs_diff(center.0)<=radius as u32&&c.1.abs_diff(center.1)<=radius as u32);
    }
    fn visit(&mut self,chunk:(i32,i32),complete:bool){
        if !complete&&!self.pending.iter().any(|(c,_)|*c==chunk){
            self.pending.push_front((chunk,0));
        }
    }
    fn finish_batch(&mut self,chunk:(i32,i32),next:usize,complete:bool){
        if !complete{self.pending.push_back((chunk,if next<256{next}else{0}));}
    }
    fn forget_tiles(&mut self,tiles:&HashSet<(i32,i32)>){
        let evicted=|c:(i32,i32)|tiles.contains(&(c.0.div_euclid(TILE_EDGE/16),c.1.div_euclid(TILE_EDGE/16)));
        self.pending.retain(|(c,_)|!evicted(*c));
    }
}
struct Level {
    background:BackgroundQueue,
    // Number of genuine one-block samples in each resident chunk.
    chunk_counts:HashMap<(i32,i32),u16>,
    generation:u32,
    revision:u64,
    disk_retry:HashMap<(i32,i32),u64>,
    disk_waiting:HashSet<(i32,i32)>,
    cells: CellStore,
    dirty_tiles:HashSet<(i32,i32)>,
    dirty_cells:HashSet<(i32,i32)>,
    legacy_cells:HashSet<(i32,i32)>,
    disk_seen:HashSet<(i32,i32)>,
    /// 还没采的网格点，由近到远（一圈一圈往外排，不排序）。
    pending: Vec<(i32, i32)>,
    /// `pending` 读到哪了。
    cursor: usize,
    /// 队列是按哪个视野排的。
    built_cx: f64,
    built_cz: f64,
    built_cols: i32,
    built_rows: i32,
    built_step: f64,
    built_q: i32,
    built_roster:u64,
    built_limit:Option<(i32,i32,i32)>,
    built_ms:u64,
    /// 探过但区块还没加载的网格点：隔一阵再试。
    missing: HashSet<(i32, i32)>,
    missing_queue: VecDeque<(i32,i32)>,
    /// `missing` 是在玩家站在哪儿的时候记的；走远了就作废重问。
    missing_at: [f64; 2],
    /// 最后一次被用到是第几帧（层数超了按它淘汰）。
    used: u64,
    /// 洞穴带采样用的"玩家高度"（换高度换了一截就得把探空的格子重来）。
    band_y: i32,
    cave_repair_cursor:usize,
    cave_palette:HashMap<u32,CaveVoxel>,
    /// 上次重排队列是第几帧（0.8.2：拖动时用它限流，别每一帧都重排）。
    repack: u64,
}

impl Level {
    fn new() -> Self {
        Self {
            generation:LEVEL_GENERATION.fetch_add(1,Ordering::Relaxed),revision:0,disk_retry:HashMap::new(),disk_waiting:HashSet::new(),
            background:BackgroundQueue::default(),
            chunk_counts:HashMap::new(),
            cells: CellStore::default(),
            dirty_tiles:HashSet::new(),dirty_cells:HashSet::new(),legacy_cells:HashSet::new(),disk_seen:HashSet::new(),
            pending: Vec::new(),
            cursor: 0,
            built_cx: 0.0,
            built_cz: 0.0,
            built_cols: -1,
            built_rows: -1,
            built_step: 0.0,
            built_q: -1,
            built_roster:u64::MAX,
            built_limit:None,
            built_ms:0,
            missing: HashSet::new(),
            missing_queue: VecDeque::new(),
            missing_at: [f64::MIN; 2],
            used: 0,
            band_y: i32::MIN,
            cave_repair_cursor:0,
            cave_palette:HashMap::new(),
            repack: 0,
        }
    }

    fn put_cell(&mut self,k:(i32,i32),cell:Cell)->Option<Cell>{
        let old=self.cells.insert(k,cell);
        let was=old.as_ref().is_some_and(Cell::recorded);
        if cell.recorded()&&!was{
            let c=(k.0.div_euclid(16),k.1.div_euclid(16));
            *self.chunk_counts.entry(c).or_default()+=1;
        }else if !cell.recorded()&&was{
            let c=(k.0.div_euclid(16),k.1.div_euclid(16));
            if let Some(n)=self.chunk_counts.get_mut(&c){*n=n.saturating_sub(1);if *n==0{self.chunk_counts.remove(&c);}}
        }
        old
    }
    fn rebuild_chunk_counts(&mut self){
        self.chunk_counts.clear();
        for (k,c) in self.cells.iter(){if c.recorded(){*self.chunk_counts.entry((k.0.div_euclid(16),k.1.div_euclid(16))).or_default()+=1;}}
    }
    fn mark_missing(&mut self,k:(i32,i32)){
        if self.missing.len()<MISSING_CAP&&self.missing.insert(k){self.missing_queue.push_back(k);}
    }
    fn clear_missing(&mut self){self.missing.clear();self.missing_queue.clear();}
    // Retry in FIFO order, not hash-table iteration order. If a failed
    // native probe requeues its cell, other pending cells still get a turn.
    fn take_missing(&mut self,budget:usize)->Vec<(i32,i32)>{
        let mut out=Vec::with_capacity(budget);
        for _ in 0..budget.saturating_mul(4){
            if out.len()>=budget{break}
            let Some(k)=self.missing_queue.pop_front()else{break};
            if self.missing.remove(&k)&&!recorded_sample(self,k){
                if self.disk_seen.contains(&tile_of(k)){out.push(k);}
                else{self.disk_waiting.insert(tile_of(k));}
            }
        }
        out
    }

    /// 洞穴带跟着人上下走：人换了高度，之前"这几格是空气"的结论只对旧高度成立，
    /// 全部丢掉重探（有颜色的格子照旧留着，明暗也不动）。丢掉过就返回 true，队列要重排。
    fn shift_band(&mut self, band: i32) -> bool {
        if band.abs_diff(self.band_y) < CAVE_SHIFT as u32 {
            return false;
        }
        self.band_y = band;
        let before = self.cells.len();
        self.cells.retain(|k,cell|cell.recorded()||self.dirty_cells.contains(k));
        let changed=before!=self.cells.len();if changed{self.revision=self.revision.wrapping_add(1);}changed
    }

    /// 队里还剩多少列没采。
    fn remaining(&self) -> usize {
        self.pending.len().saturating_sub(self.cursor)
    }

    /// 整个作废（格子太多时用）：下次按当前视野重排。
    fn clear(&mut self) {
        let before=self.cells.len();self.cells.retain(|k,_|self.dirty_cells.contains(k));
        if before!=self.cells.len(){self.revision=self.revision.wrapping_add(1);}
        self.background=BackgroundQueue::default();
        self.rebuild_chunk_counts();
        self.disk_seen.clear();self.disk_retry.clear();self.disk_waiting.clear();
        self.pending.clear();
        self.cursor = 0;
        self.clear_missing();
        self.built_cols = -1;
        self.built_rows = -1;
        self.built_q = -1;
    }
}

/// 缓存层的键：采样间距 + 看哪一层（0 地表，1 切片，2 洞穴地面投影）+ 层高。
type LevelKey = (i32, u8, i32);
fn layer_key(q:i32,mode:u8,y:i32)->LevelKey{(q,mode,if mode==0{0}else{y})}

/// Independent per-dimension display/recording settings. A remote map tab
/// must never adopt the local player's height from a different dimension.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct CaveView { mode:u8, y:i32, auto:bool }
impl CaveView {
    fn for_dim(dim:&str)->Self {Self{mode:if roofed(dim){CAVE_FLOOR}else{0},y:64,auto:true}}
    fn observe(&mut self,player_y:Option<f64>){
        if self.mode!=0 && self.auto {
            if let Some(y)=player_y.filter(|v|v.is_finite()){self.y=if self.mode==CAVE_FLOOR{snap_cave_y(y)}else{snap_auto_y(y)};}
        }
    }
    fn key(self,q:i32)->LevelKey{layer_key(q,self.mode,self.y)}
    fn step(&mut self,delta:i32){
        if self.mode!=0 {self.auto=false;self.y=self.y.saturating_add(delta).clamp(MIN_LAYER_Y,MAX_LAYER_Y);}
    }
}

/// 一个维度的地图缓存：每个（采样间距, 层级）一份，缩放和换层都不用重新采。
struct ChunkRoster {
    cursor:Option<ChunkDeltaCursor>,
    loaded:Option<Arc<HashSet<(i32,i32)>>>,
    revision:u64,
    last_poll:Option<u64>,
}
impl ChunkRoster {
    fn new()->Self{Self{cursor:None,loaded:None,revision:0,last_poll:None}}
    fn update(&mut self,host:&dyn ClientHost,world:&LevelRef,now:u64){
        if self.last_poll.is_some_and(|t|now.saturating_sub(t)<100){return}
        self.last_poll=Some(now);
        let Some(delta)=host.level_chunk_deltas(*world,self.cursor)else{
            self.cursor=None;
            if self.loaded.take().is_some(){self.revision=self.revision.wrapping_add(1);}
            return
        };
        self.cursor=Some(delta.cursor);
        let mut changed=false;
        if delta.full||self.loaded.is_none(){
            let loaded:HashSet<_>=delta.changes.iter().filter(|c|c.loaded).map(|c|(c.pos[0],c.pos[1])).collect();
            changed=self.loaded.as_ref().is_none_or(|old|old.as_ref()!=&loaded);
            self.loaded=Some(Arc::new(loaded));
        }else if !delta.changes.is_empty(){
            let loaded=Arc::make_mut(self.loaded.as_mut().unwrap());
            for c in delta.changes{
                let k=(c.pos[0],c.pos[1]);
                changed|=if c.loaded{loaded.insert(k)}else{loaded.remove(&k)};
            }
        }
        if changed{self.revision=self.revision.wrapping_add(1);}
    }
}

struct DimCache {
    roster:ChunkRoster,
    /// 缓存层。
    levels: HashMap<LevelKey, Level>,
    cave:CaveView,
    /// 当前视野用的采样间距（画和算坐标都按它）。
    q: i32,
    center_x: f64,
    center_z: f64,
    /// 一个 GUI 像素盖几个方块。
    scale: f64,
    /// 有没有把中心放到过玩家脚下。
    seeded: bool,
    /// 跟着玩家走（0.8.0：手指拖过地图就固定在这里，按 P 或回中才重新跟随）。
    follow: bool,
}

impl DimCache {
    fn new() -> Self {Self::for_dim("")}
    fn for_dim(dim:&str)->Self {
        Self {
            levels: HashMap::new(),
            roster:ChunkRoster::new(),
            cave:CaveView::for_dim(dim),
            q: 1,
            center_x: 0.0,
            center_z: 0.0,
            scale: DEFAULT_SCALE,
            seeded: false,
            follow: true,
        }
    }

    /// 取（或建）某一层的缓存；层数超了就丢掉最久没用的那一层。
    fn level_mut(&mut self, key: LevelKey, frame: u64) -> &mut Level {
        if !self.levels.contains_key(&key) && self.levels.len() >= MAX_LEVELS {
            let victim = self
                .levels
                .iter()
                .filter(|(_,level)|level.dirty_tiles.is_empty())
                .min_by_key(|(_, level)| level.used)
                .map(|(other, _)| *other);
            if let Some(victim) = victim {
                self.levels.remove(&victim);
            }
        }
        let level = self.levels.entry(key).or_insert_with(Level::new);
        level.used = frame;
        level
    }
}

/// 世界坐标 → 网格下标（采样点在间距的整数倍上）。
fn grid(x: f64, q: i32) -> i32 {
    (x / q as f64).round() as i32
}

// Per-mod dynamic texture, not the globally shared horizon/modimage slot.
const MAP_TEXTURE_ID:&str="nclr_minimap:world_terrain";
const MAP_TEXTURE_MAX:i32=1024;
const MAP_TEXTURE_MARGIN:i32=96;
const MAP_TEXTURE_REFRESH:u64=250;
static MAP_TEXTURE_ALLOCATED:AtomicBool=AtomicBool::new(false);
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct MapImageFrame{origin:[i32;2],size:[i32;2],stride:i32}
impl MapImageFrame{
    fn new(area:[f32;4],center:[f64;2],scale:f64)->Option<Self>{
        if !scale.is_finite()||scale<=0.||!center.iter().all(|v|v.is_finite())||
            !area.iter().all(|v|v.is_finite())||area[2]<=0.||area[3]<=0.{return None}
        let n=scale.floor().clamp(1.,64.)as u32;
        let stride=(1u32<<(31-n.leading_zeros()))as i32;
        let mut origin=[0;2];let mut size=[0;2];
        for axis in 0..2{
            let half=f64::from(area[axis+2])*scale/2.;
            let lo=((center[axis]-half)/f64::from(stride)).floor()as i32;
            let hi=((center[axis]+half)/f64::from(stride)).ceil()as i32;
            let need=hi.checked_sub(lo)?.max(1);
            // Never lose exact detail merely to fit an oversized screen.
            // The rectangle renderer handles views wider than the atlas.
            if need>MAP_TEXTURE_MAX{return None}
            let pad=((MAP_TEXTURE_MAX-need)/2).min(MAP_TEXTURE_MARGIN);
            size[axis]=need+pad*2;
            origin[axis]=lo.checked_sub(pad)?.checked_mul(stride)?;
        }
        Some(Self{origin,size,stride})
    }
    fn bounds(self)->[f64;4]{
        [f64::from(self.origin[0]),f64::from(self.origin[1]),
         f64::from(self.origin[0])+f64::from(self.size[0]*self.stride),
         f64::from(self.origin[1])+f64::from(self.size[1]*self.stride)]
    }
    fn covers(self,area:[f32;4],center:[f64;2],scale:f64)->bool{
        let b=self.bounds();let x=f64::from(area[2])*scale*0.5;let z=f64::from(area[3])*scale*0.5;
        center[0]-x>=b[0]&&center[1]-z>=b[1]&&center[0]+x<=b[2]&&center[1]+z<=b[3]
    }
    fn dst(self,area:[f32;4],center:[f64;2],scale:f64)->[f32;4]{
        [area[0]+area[2]*0.5+((f64::from(self.origin[0])-center[0])/scale)as f32,
         area[1]+area[3]*0.5+((f64::from(self.origin[1])-center[1])/scale)as f32,
         (f64::from(self.size[0]*self.stride)/scale)as f32,
         (f64::from(self.size[1]*self.stride)/scale)as f32]
    }
    fn sample(self,k:(i32,i32))->Option<(usize,u16)>{
        let x=k.0.checked_sub(self.origin[0])?;let z=k.1.checked_sub(self.origin[1])?;
        if x<0||z<0||x>=self.size[0]*self.stride||z>=self.size[1]*self.stride{return None}
        let dx=2*x.rem_euclid(self.stride)+1-self.stride;
        let dz=2*z.rem_euclid(self.stride)+1-self.stride;
        Some(((z/self.stride*self.size[0]+x/self.stride)as usize,(dx*dx+dz*dz)as u16))
    }
}
#[derive(Clone,Debug,PartialEq,Eq)]
struct ImageScope{archive:String,dim:String,layer:LevelKey,color:u8,generation:u32}
#[derive(Clone)]
struct ImageMeta{scope:ImageScope,frame:MapImageFrame,revision:u64,filled:usize}
struct TextureBuild{
    meta:ImageMeta,chunks:VecDeque<(i32,i32)>,rgba:Vec<u8>,distance:Vec<u16>,
}
impl TextureBuild{
    fn new(scope:ImageScope,frame:MapImageFrame,level:&Level,center:[f64;2])->Self{
        let b=frame.bounds();let mut chunks:Vec<_>=level.chunk_counts.keys().copied().filter(|&(x,z)|{
            let x=f64::from(x)*16.;let z=f64::from(z)*16.;
            x<b[2]&&x+16.>b[0]&&z<b[3]&&z+16.>b[1]
        }).collect();
        let c=((center[0].floor()as i32).div_euclid(16),(center[1].floor()as i32).div_euclid(16));
        chunks.sort_unstable_by_key(|&k|(region_distance(k,c),k));
        let n=(frame.size[0]*frame.size[1])as usize;
        Self{meta:ImageMeta{scope,frame,revision:level.revision,filled:0},chunks:chunks.into(),
            rgba:vec![0;n*4],distance:if frame.stride==1{Vec::new()}else{vec![u16::MAX;n]}}
    }
    fn paint(&mut self,level:&Level,chunk:(i32,i32)){
        let Some(cells)=level.cells.chunks.get(&chunk)else{return};
        for (i,cell) in cells.iter(){
            if !cell.recorded(){continue}
            let Some((at,distance))=self.meta.frame.sample(cell_position(chunk,i))else{continue};
            // A zoomed-out texel represents a group of blocks. Choose an actual
            // nearest observation, never generate an unobserved terrain colour.
            if let Some(old)=self.distance.get_mut(at){
                if distance>=*old{continue}*old=distance;
            }
            let rgba=&mut self.rgba[at*4..at*4+4];
            let was=rgba[3]!=0;let color=mode_cell_color(cell,self.meta.scope.color);
            if color==0{rgba.fill(0);if was{self.meta.filled=self.meta.filled.saturating_sub(1);}}
            else{
                rgba.copy_from_slice(&[((color>>16)&255)as u8,((color>>8)&255)as u8,(color&255)as u8,255]);
                if !was{self.meta.filled+=1;}
            }
        }
    }
}
#[derive(Default)]
struct MapTexture{
    build:Option<TextureBuild>,uploaded:Option<ImageMeta>,last_upload:u64,failed:bool,
}
// Frame hook owns texture uploads. ScreenRenderPost only composes bounded
// batches and draws; no image upload is performed while panning.
pub(crate) fn upload_texture(host:&mut dyn ClientHost){
    if !is_open(host){
        if MAP_TEXTURE_ALLOCATED.swap(false,Ordering::Relaxed){
            if let Ok(id)=Identifier::parse(MAP_TEXTURE_ID){let _=host.free_dynamic_texture(&id);}
        }
        if let Ok(mut st)=STATE.try_lock(){
            if st.terrain.texture.build.is_some()||st.terrain.texture.uploaded.is_some()||st.terrain.texture.failed{
                st.terrain.texture=MapTexture::default();
            }
        }
        return
    }
    if host.hook_budget_remaining().is_some_and(|ms|ms<30){return}
    let job={
        let Ok(mut st)=STATE.try_lock()else{return};
        if st.drag.as_ref().is_some_and(|d|d.moved)||!st.terrain.texture.build.as_ref().is_some_and(|b|b.chunks.is_empty()){return}
        // Reject a queued image after archive, dimension, layer or color change.
        let dim=view_dim_of(&st);
        let Some(b)=st.terrain.texture.build.as_ref()else{return};
        let scope=&b.meta.scope;
        let valid=scope.archive==st.world_key&&scope.dim==dim&&scope.color==st.color_mode
            &&st.caches.get(&dim).is_some_and(|c|c.cave.key(1)==scope.layer&&
                c.levels.get(&scope.layer).is_some_and(|l|l.generation==scope.generation));
        if !valid{st.terrain.texture.build=None;return}
        st.terrain.texture.build.take().unwrap()
    };
    let Ok(id)=Identifier::parse(MAP_TEXTURE_ID)else{return};
    let frame=job.meta.frame;
    let (w,h)=(frame.size[0]as u32,frame.size[1]as u32);
    let allocated=MAP_TEXTURE_ALLOCATED.load(Ordering::Relaxed);
    let ok=if allocated{
        host.update_dynamic_texture(&id,w,h,&job.rgba).is_ok()
    }else{host.create_dynamic_texture(&id,w,h,&job.rgba).is_ok()};
    let ok=if !ok&&allocated{
        // Changing dimensions or a resource reload can invalidate the slot.
        let _=host.free_dynamic_texture(&id);
        host.create_dynamic_texture(&id,w,h,&job.rgba).is_ok()
    }else{ok};
    MAP_TEXTURE_ALLOCATED.store(ok,Ordering::Relaxed);
    let mut st=lock(&STATE);
    if st.world_key!=job.meta.scope.archive{return}
    let tex=&mut st.terrain.texture;
    tex.last_upload=host.millis();
    if ok{tex.uploaded=Some(job.meta);}
    else{tex.uploaded=None;tex.failed=true;}
}
fn texture_stage(host:&dyn ClientHost,tex:&mut MapTexture,level:&Level,scope:ImageScope,
    area:[f32;4],center:[f64;2],scale:f64,dragging:bool,restored:bool)->bool{
    if tex.failed{return false}
    let Some(frame)=MapImageFrame::new(area,center,scale)else{tex.build=None;return false};
    let now=host.millis();
    if tex.uploaded.as_ref().is_some_and(|m|m.scope!=scope){tex.uploaded=None;}
    if tex.build.as_ref().is_some_and(|b|b.meta.scope!=scope||b.meta.frame.stride!=frame.stride
        ||!b.meta.frame.covers(area,center,scale)){tex.build=None;}
    let changed=tex.uploaded.as_ref().is_none_or(|m|m.frame.stride!=frame.stride||
        !m.frame.covers(area,center,scale)||(m.revision!=level.revision&&now.saturating_sub(tex.last_upload)>=MAP_TEXTURE_REFRESH));
    if !dragging&&!restored{
        if tex.build.is_none()&&changed{
            tex.build=Some(TextureBuild::new(scope,frame,level,center));
        }
        if let Some(b)=tex.build.as_mut(){
            let began=host.millis();
            for i in 0..MAP_BUILD_CHUNKS{
                if i>0&&host.millis().saturating_sub(began)>=MAP_BUILD_MS{break}
                let Some(chunk)=b.chunks.pop_front()else{break};
                b.paint(level,chunk);
            }
        }
    }
    true
}
// The small preview mosaic is used only while an image is pending or the
// user pans outside its padded frame. Unknown columns remain black.
fn texture_preview(draw:&mut dyn DrawContext,level:&Level,mode:u8,area:[f32;4],
    center:[f64;2],scale:f64,covered:Option<[f32;4]>)->usize{
    let step=(area[2].max(area[3])/40.).ceil().max(8.);
    let mut batch=Vec::new();
    let [rx,ry,rw,rh]=area;
    let mut y=ry;
    while y<ry+rh{
        let mut x=rx;
        while x<rx+rw{
            let w=step.min(rx+rw-x);let h=step.min(ry+rh-y);
            if !covered.is_some_and(|r|x>=r[0]&&y>=r[1]&&x+w<=r[0]+r[2]&&y+h<=r[1]+r[3]){
                let k=((center[0]+f64::from(x+w*0.5-rx-rw*0.5)*scale).floor()as i32,
                    (center[1]+f64::from(y+h*0.5-ry-rh*0.5)*scale).floor()as i32);
                if let Some(c)=display_sample(Some(level),k){
                    let color=mode_cell_color(&c,mode);
                    if color!=0{batch.push(GuiDraw::Fill{x0:x.round()as i32,y0:y.round()as i32,
                        x1:(x+w).round()as i32,y1:(y+h).round()as i32,color});}
                }
            }
            x+=step;
        }
        y+=step;
    }
    let _=draw.gui_paint(&batch);batch.len()
}
#[test]fn texture_frame_holds_margin_and_preserves_world_coordinates(){
    let area=[0.,0.,320.,240.];let f=MapImageFrame::new(area,[-12.5,7.25],1.).unwrap();
    assert!(f.covers(area,[-12.5,7.25],1.)&&f.covers(area,[20.,20.],1.));
    assert!(!f.covers(area,[2000.,20.],1.));
    assert_eq!(f.stride,1);
    let p=f.dst(area,[-12.5,7.25],1.);
    let q=f.dst(area,[-11.5,7.25],1.);
    assert_eq!(p[0]-q[0],1.);
    assert!(MapImageFrame::new([0.,0.,2100.,240.],[0.,0.],1.).is_none());
    let coarse=MapImageFrame::new(area,[0.,0.],32.).unwrap();assert_eq!(coarse.stride,32);
}
#[test]fn texture_coarse_pixel_chooses_actual_nearest_observation(){
    let mut l=Level::new();
    l.put_cell((0,0),Cell{color:0xffaa0000,shaded:0xffaa0000,..Cell::default()});
    l.put_cell((1,1),Cell{color:0xff00bb00,shaded:0xff00bb00,..Cell::default()});
    let frame=MapImageFrame{origin:[0,0],size:[2,2],stride:4};
    let scope=ImageScope{archive:"a".into(),dim:"d".into(),layer:(1,0,0),color:0,generation:l.generation};
    let mut b=TextureBuild::new(scope,frame,&l,[0.,0.]);b.paint(&l,(0,0));
    assert_eq!(&b.rgba[..4],&[0,0xbb,0,255]);
    assert!(b.rgba[4..].iter().all(|&v|v==0));
}
#[test]fn texture_only_paints_genuine_samples_and_handles_negative_chunks(){
    let mut l=Level::new();l.put_cell((-1,-1),Cell{color:0xff123456,shaded:0xff123456,..Cell::default()});
    let frame=MapImageFrame{origin:[-16,-16],size:[32,32],stride:1};
    let scope=ImageScope{archive:"a".into(),dim:"d".into(),layer:(1,0,0),color:0,generation:l.generation};
    let mut b=TextureBuild::new(scope,frame,&l,[0.,0.]);
    b.paint(&l,(-1,-1));
    let (at,_)=frame.sample((-1,-1)).unwrap();
    assert_eq!(&b.rgba[at*4..at*4+4],&[0x12,0x34,0x56,255]);
    assert_eq!(b.meta.filled,1);
    assert_eq!(b.rgba.iter().filter(|&&v|v==255).count(),1);
}
/// 画好的地形批次：视野和缓存没变就直接复用，不再每帧重排几万个矩形。
struct TerrainBuild {
    chunks:VecDeque<(i32,i32)>,
    batch:Vec<GuiDraw>,
    filled:usize,
    dim:String,
    key:[i64;14],
    shape:[i64;13],
    center:[f64;2],
    cells:usize,
    versions:Vec<(LevelKey,u32,u64)>,
}
struct Terrain {
    last_view:Option<(String,f64,f64,f64,bool,CaveView)>,
    texture:MapTexture,
    build:Option<TerrainBuild>,
    last_restore:Option<u64>,
    batch: Vec<GuiDraw>,
    dim: String,
    /// 画这份批次时的视野：中心 x/z、步长、列数、行数、格子边长、地图区矩形、采样间距、层级、层高、着色模式。
    key: [i64; 14],
    /// 形状（不含中心）：缩放、列行数、格子边长、地图区、层级、层高、
    /// 拖动中的半分辨率、着色模式。形状一样就能整体平移，不用重排。
    shape: [i64; 13],
    /// 这份批次是按哪个世界中心画的（平移的基准）。
    orig: [f64; 2],
    /// 已经整体平移了多少像素（相对 `orig`）。
    shift: [i32; 2],
    /// 这一屏实际画出了多少格（给"还没有地图"提示用）。
    filled: usize,
    /// 画的时候缓存里有多少格。
    cells: usize,
    versions:Vec<(LevelKey,u32,u64)>,
    /// 第几帧画的。
    built: u64,
}

fn terrain_translation(center:[f64;2],origin:[f64;2],scale:f64)->[i32;2]{
    if !scale.is_finite()||scale<=0.{return [0,0]}
    // Moving the map camera east moves the already-rendered terrain west.
    [((origin[0]-center[0])/scale).round()as i32,((origin[1]-center[1])/scale).round()as i32]
}
impl Terrain {
    fn new() -> Self {
        Self {
            last_view:None,texture:MapTexture::default(),build:None,last_restore:None,
            batch: Vec::new(),
            dim: String::new(),
            key: [i64::MIN; 14],
            shape: [i64::MIN; 13],
            orig: [0.0, 0.0],
            shift: [0, 0],
            filled: 0,
            cells: 0,versions:Vec::new(),
            built: 0,
        }
    }
}

/// 按下时记一笔记号：`moved` 为假就是轻点，抬起时开右键菜单。
/// 0.6.3 起不再记中心点/维度了——地图不能拖，永远跟着玩家。
#[derive(Clone, Debug, PartialEq, Eq)]
struct ChunkRange {
    from: [i32;2],
    to: [i32;2],
    dim: String,
    archive: String,
}
impl ChunkRange {
    fn bounds(&self)->([i32;2],[i32;2]){
        ([self.from[0].min(self.to[0]),self.from[1].min(self.to[1])],
         [self.from[0].max(self.to[0]),self.from[1].max(self.to[1])])
    }
    fn count(&self)->u64{
        let (a,b)=self.bounds();
        ((i64::from(b[0])-i64::from(a[0])+1)as u64)
            .saturating_mul((i64::from(b[1])-i64::from(a[1])+1)as u64)
    }
    fn text(&self)->String{
        let(a,b)=self.bounds();format!("C: ({}, {}) - ({}, {})",a[0],a[1],b[0],b[1])
    }
    fn current_for(&self,dim:&str,archive:&str)->bool{self.dim==dim&&self.archive==archive}
}
/// Convert GUI coordinates through the viewed dimension's map transform.
fn chunk_at_view(point:[f32;2],area:[f32;4],cx:f64,cz:f64,scale:f64)->Option<[i32;2]>{
    if !point.iter().chain(area.iter()).all(|v|v.is_finite())||!cx.is_finite()||!cz.is_finite()||!scale.is_finite()||scale<=0.0||area[2]<=0.0||area[3]<=0.0{return None}
    let x=point[0].clamp(area[0],area[0]+area[2]);
    let z=point[1].clamp(area[1],area[1]+area[3]);
    let wx=cx+f64::from(x-area[0]-area[2]*0.5)*scale;
    let wz=cz+f64::from(z-area[1]-area[3]*0.5)*scale;
    if !wx.is_finite()||!wz.is_finite(){return None}
    Some([(wx.floor()as i32).div_euclid(16),(wz.floor()as i32).div_euclid(16)])
}
/// One clipped rectangle, never a per-chunk loop.
fn chunk_arm_rect(screen:[f32;2])->[f32;4]{
    let w=192.0_f32.min((screen[0]-12.0).max(1.0));
    [(screen[0]-w)*0.5,4.0,w,19.0]
}
fn chunk_range_rect(range:&ChunkRange,area:[f32;4],cx:f64,cz:f64,scale:f64)->Option<[f32;4]>{
    if !scale.is_finite()||scale<=0.0||!cx.is_finite()||!cz.is_finite(){return None}
    let(a,b)=range.bounds();
    let mx=f64::from(area[0]+area[2]*0.5);let mz=f64::from(area[1]+area[3]*0.5);
    let px=|block:f64|mx+(block-cx)/scale;let pz=|block:f64|mz+(block-cz)/scale;
    let x0=px(f64::from(a[0])*16.0).max(f64::from(area[0]));
    let z0=pz(f64::from(a[1])*16.0).max(f64::from(area[1]));
    let x1=px((f64::from(b[0])+1.0)*16.0).min(f64::from(area[0]+area[2]));
    let z1=pz((f64::from(b[1])+1.0)*16.0).min(f64::from(area[1]+area[3]));
    if x1<=x0||z1<=z0{return None}
    Some([x0 as f32,z0 as f32,(x1-x0)as f32,(z1-z0)as f32])
}
struct Drag {
    from: [f32; 2],
    moved: bool,
    button: i32,
    chunk: Option<ChunkRange>,
    touch_selection: bool,
}

fn start_map_drag(st:&mut Maps,point:[f32;2],screen:[f32;2],button:i32)->bool{
 if !matches!(button,0|1)||!hit(map_rect(screen),point){return false}
 if st.drag.as_ref().is_some_and(|d|d.button!=button){return false}
 let touch_selection=st.chunk_armed&&button==0;
 let select=button==1||touch_selection;
 st.chunk_armed=false;st.chunk_selection=None;
 let chunk=if select{
  let dim=view_dim_of(st);
  st.caches.get(&dim).and_then(|c|chunk_at_view(point,map_rect(screen),c.center_x,c.center_z,c.scale))
   .map(|corner|ChunkRange{from:corner,to:corner,dim,archive:st.world_key.clone()})
 }else{None};
 st.drag=Some(Drag{from:point,moved:false,button,chunk,touch_selection});
 st.selected=None;
 true
}
struct Menu {
    world: [i32; 3],
    /// 真要传送时用的 Y：Y 层模式下点到空洞就落在这一层，点到实心就落到地表。
    tp_y: i32,
    point: [f32; 2],
    dim: String,
    biome: String,
    /// 从已有标点弹出来的菜单：存标点名字（菜单条目和动作不一样）。
    waypoint: Option<String>,
    /// `tp_y` 是不是可靠的落脚高度（区块已加载算出来的 / 标点自己存的）。
    /// 不可靠时传送到目标维度后等区块加载完再修正落脚点。
    y_known: bool,
    chunk_range: Option<ChunkRange>,
    distance: Option<f64>,
}

struct JumpDialog{
 widgets:Widgets,fields:[WidgetId;2],go:WidgetId,cancel:WidgetId,
 archive:String,dim:String,recording_dim:String,screen:[f32;2],warning:String
}
struct Dialog {
    widgets: Widgets,
    field: WidgetId,
    // X/Y/Z are all editable; dimension conversion never guesses Y.
    coords: [WidgetId;3],
    dim_prev:WidgetId, dim_next:WidgetId, auto_button:WidgetId,
    dim_choices:Vec<String>, auto:bool, anchor:Option<wc::Anchor>,
    warning:String, archive:String, screen:[f32;2],
    save: WidgetId,
    cancel: WidgetId,
    color: usize,
    /// 0.15.0：标点图标（0 首字母 / 1 星 / 2 心 / 3 旗 / 4 家 / 5 骷髅 / 6 菱形 / 7 十字）。
    icon: u8,
    /// 0.16.0：8 个图标选择按钮的 WidgetId（原版 widget_button，不再自绘）。
    icon_buttons: Vec<WidgetId>,
    dim: String,
    /// 0.12.0：编辑已有标点时存旧名字；新建时为 None。
    editing: Option<String>,
}

struct Info {
    pos: [i32; 3],
    dim: String,
    biome: String,
}

struct Maps {
    caches: HashMap<String, DimCache>,
    current: String,
    /// 0.12.0：顶部四页标签选中的页（0 玩家 / 1 主世界 / 2 下界 / 3 末地）。
    tab: u8,
    /// 0.12.0：区块网格开关。
    grid: bool,
    selected: Option<String>,
    drag: Option<Drag>,
    chunk_selection: Option<ChunkRange>,
    chunk_armed: bool,
    frames: u64,
    markers: Vec<Marker>,
    marker_dim:String,
    marker_at:u64,
    menu: Option<Menu>,
    dialog: Option<Dialog>,
    jump: Option<JumpDialog>,
    info: Option<Info>,
    list_open: bool,
    /// 0.13.0：着色模式（0 标准 / 1 高度 / 2 群系 / 3 光照）。
    color_mode: u8,
    /// 0.13.0：史莱姆区块叠加层（主世界，拿到世界种子时可用）。
    slime: bool,
    /// 0.13.0：自定义维度页签（按遇到顺序追加）。
    dims: Vec<String>,
    /// 0.13.0：页签超过 4 个时的翻页偏移。
    tab_page: usize,
    /// 0.13.0：地图缓存有未落盘改动。
    dirty: bool,
    recovering: bool,
    storage_blocked: bool,
    save_error: bool,
    flush_cursor: usize,
    /// 0.13.0：当前存档/服务器标识（决定缓存文件名，换世界清空内存地图）。
    world_key: String,
    /// 0.13.0：上一次看到的死亡点（用于自动创建「死亡点」标点）。
    last_death: Option<(String, [i32; 3])>,
    /// 0.14.0：是否显示地图上的标点（H 键开关，像 Xaero 的隐藏路点显示）。
    show_waypoints: bool,
    lod_blocks: f64,
    lod_chunks: u64,
    lod_age: u64,
    notice: Option<(String, u64)>,
    terrain: Terrain,
}

static STATE: LazyLock<Mutex<Maps>> = LazyLock::new(|| {
    Mutex::new(Maps {
        caches: HashMap::new(),
        current: String::new(),
        tab: 0,
        grid: false,
        color_mode: 0,
        slime: false,
        dims: Vec::new(),
        tab_page: 0,
        dirty: false,
        recovering:false,storage_blocked:false,save_error:false,flush_cursor:0,
        world_key: String::new(),
        last_death: None,
        show_waypoints: true,
        selected: None,
        drag: None,
        chunk_selection:None,
        chunk_armed:false,
        frames: 0,
        markers: Vec::new(),
        marker_dim:String::new(),
        marker_at:0,
        menu: None,
        dialog: None,
        jump: None,
        info: None,
        list_open: false,
        lod_blocks: 256.0,
        lod_chunks: 1024,
        lod_age: 0,
        notice: None,
        terrain: Terrain::new(),
    })
});

/// 方块状态 → 地图色：查一次就记住，同一种方块不再反复过宿主边界。
static MAP_RGB: LazyLock<Mutex<HashMap<BlockState, u32>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 路点面板里每一行现在占的矩形（画完写、点时读）。
static PANEL_ROWS: Mutex<Vec<(String, [f32; 4])>> = Mutex::new(Vec::new());
struct PanelUi{widgets:Widgets,field:WidgetId,rect:[f32;4],scroll:usize,total:usize,shown:usize,last:String}
static PANEL_UI:Mutex<Option<PanelUi>>=Mutex::new(None);
fn panel_rect(screen:[f32;2])->[f32;4]{
 let width=208.0_f32.min(screen[0]*0.42);
 let [_,my,_,mh]=map_rect(screen);
 [(screen[0]-width-8.).max(6.),my+8.,width,(mh-16.).max(80.)]
}
fn panel_field_rect(screen:[f32;2])->[f32;4]{let[x,y,w,_]=panel_rect(screen);[x+6.,y+20.,(w-12.).max(8.),20.]}
fn panel_nav_rects(screen:[f32;2])->[[f32;4];3]{let[x,y,w,h]=panel_rect(screen);let slot=((w-16.)/3.).max(1.);[[x+4.,y+h-23.,slot,18.],[x+8.+slot,y+h-23.,slot,18.],[x+12.+2.*slot,y+h-23.,slot,18.]]}
fn panel_blur(host:&dyn ClientHost){if let Some(ui)=lock(&PANEL_UI).as_mut(){ui.widgets.set_focus(host,None);}}
fn panel_reset(host:&dyn ClientHost){panel_blur(host);*lock(&PANEL_UI)=None;}
fn panel_move(ui:&mut PanelUi,delta:i32){ui.scroll=(ui.scroll as i64+i64::from(delta)).clamp(0,ui.total.saturating_sub(ui.shown)as i64)as usize;}
fn panel_point_matches(p:&waypoints::Waypoint,query:&str,show_disabled:bool)->bool{
 (show_disabled||!p.disabled)&&waypoint_matches(p,query)
}
fn waypoint_matches(p:&waypoints::Waypoint,query:&str)->bool{
 let q=query.trim().to_lowercase();if q.is_empty(){return true}
 let name=p.name.to_lowercase();let initials:String=name.split(|c:char|!c.is_alphanumeric()).filter_map(|w|w.chars().next()).collect();
 name.contains(&q)||initials.contains(&q)||p.dim.to_lowercase().contains(&q)||dimension_name(&p.dim).contains(&q)
 ||format!("{} {} {}",p.pos[0].floor()as i32,p.pos[1].floor()as i32,p.pos[2].floor()as i32).contains(&q)
}

/// 独立启停按钮；菜单仍提供删除动作。
static PANEL_TOGGLE: Mutex<Vec<(String, [f32; 4])>> = Mutex::new(Vec::new());
/// 地图上每颗路点徽标的矩形（点它选中）。
static MARKS: Mutex<Vec<(String, [f32; 4])>> = Mutex::new(Vec::new());
/// 右键菜单每一条现在占的矩形，右边是动作号。
static MENU_HITS: Mutex<Vec<(u8, [f32; 4])>> = Mutex::new(Vec::new());
/// 上一次绘制时的界面尺寸：菜单、对话框要按它排版。
static LAST_SCREEN: Mutex<[f32; 2]> = Mutex::new([0.0; 2]);

/// 请求关掉这张屏幕：`client_tick_pre` 里真正去关。
static CLOSE: AtomicBool = AtomicBool::new(false);

/// 请求打开这张屏幕：0.10.3 起也走 `client_tick_pre`。
///
/// 0.10.1/0.10.2 是手指抬起时在 `touch_input` 钩子里直接 `mod_screen_open`，结果
/// 一戳角落地图就崩。屏幕栈不能在输入分发的中途换（引擎那边正拿着原来的 `Screen::Playing`
/// 往下走），跟关闭那条一样，必须回到 tick 里做。M 键那条一直是 tick 里开的，所以没出问题。
static OPEN: AtomicBool = AtomicBool::new(false);
static OPEN_KEY_LATCH: AtomicBool=AtomicBool::new(false);
static LAST_TRANSITION:Mutex<Option<u64>>=Mutex::new(None);
const TRANSITION_GUARD_MS:u64=200;
fn recent_transition(now:u64,then:Option<u64>)->bool{
    then.is_some_and(|t|now>=t&&now-t<TRANSITION_GUARD_MS)
}
fn recent(host:&dyn ClientHost)->bool{recent_transition(host.millis(),*lock(&LAST_TRANSITION))}
fn map_key(host:&dyn ClientHost,key:&str)->bool{
    host.mod_key(cfg::MOD_ID,"open_map").map_or(key=="key.keyboard.m",|(name,_)|name==key)
}
fn open_key_edge(latched:bool,held:bool,clicked:bool)->(bool,bool){
    if clicked { (true,!latched) }
    else if !held {(false,false)}else{(latched,false)}
}
pub(crate) fn poll_open_mapping(host:&mut dyn ClientHost){
    if !host.playing()||is_open(host){return}
    let mut clicked=false;
    // Clicks can accumulate from repeat. Drain a bounded number, coalesced
    // to one deliberate press, and never use clicks to close an open screen.
    for _ in 0..32 {if !host.consume_click(cfg::MOD_ID,"open_map"){break}clicked=true;}
    let held=host.is_down(cfg::MOD_ID,"open_map");
    let (latched,want)=open_key_edge(OPEN_KEY_LATCH.load(Ordering::Relaxed),held,clicked);
    OPEN_KEY_LATCH.store(latched,Ordering::Relaxed);
    if want&&!recent(host){open(host);}
}
pub(crate) fn key_released(host:&dyn ClientHost,event:&mut ScreenKeyReleasedPreEvent<'_>)->Flow{
    if is_open(host)&&map_key(host,event.key){OPEN_KEY_LATCH.store(false,Ordering::Relaxed);}
    Flow::Continue
}
// 0 ordinary controls; 1 original F1 clean screenshot; 2 touch-only
// variant with one visibly available restore button. Not a saved setting.
static GUI_HIDDEN: AtomicU8 = AtomicU8::new(0);
fn gui_hidden()->bool { GUI_HIDDEN.load(Ordering::Relaxed)!=0 }
fn reveal_rect(screen:[f32;2])->[f32;4] { [(screen[0]-42.).max(0.),4.,38_f32.min(screen[0].max(1.)),22.] }
fn toggle_map_gui(host:&dyn ClientHost,mode:u8){
    if crate::profiles::is_open(){return}
    {
        let mut st=lock(&STATE);
        if st.dialog.is_some()||st.jump.is_some(){return}
        st.menu=None;st.info=None;st.selected=None;st.drag=None;st.chunk_selection=None;st.chunk_armed=false;
    }
    panel_blur(host);
    lock(&PANEL_ROWS).clear();lock(&PANEL_TOGGLE).clear();lock(&MARKS).clear();lock(&MENU_HITS).clear();
    GUI_HIDDEN.store(if gui_hidden(){0}else{mode},Ordering::Relaxed);
}
fn hidden_key_allowed(key:&str)->bool {
    matches!(key,"key.keyboard.escape"|"key.keyboard.m"|"key.keyboard.p"|"key.keyboard.home"|
        "key.keyboard.equal"|"key.keyboard.keypad.add"|"key.keyboard.minus"|"key.keyboard.keypad.subtract"|
        "key.keyboard.w"|"key.keyboard.up"|"key.keyboard.s"|"key.keyboard.down"|
        "key.keyboard.a"|"key.keyboard.left"|"key.keyboard.d"|"key.keyboard.right")
}


/// 待发的传送命令：输入钩子里只拿到 `&dyn ClientHost`（发不了聊天），
/// 所以先存着，`lib.rs::client_tick_pre` 里用 `&mut dyn ClientHost` 发出去。
static PENDING_TP: Mutex<Option<String>> = Mutex::new(None);

/// 记一条要发的传送命令（下次 tick 发）。
pub(crate) fn queue_teleport(line: String) {
    *lock(&PENDING_TP) = Some(line);
}

/// 取走待发的传送命令。
pub(crate) fn take_teleport() -> Option<String> {
    lock(&PENDING_TP).take()
}

fn lock<T>(mutex: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn is_open(host: &dyn ClientHost) -> bool {
    host.mod_screen() == Some(MAP_SCREEN)
}

/// 请求打开：只记一笔，真正的 `mod_screen_open` 留到下一个 tick。
pub(crate) fn request_open() {
    OPEN.store(true, Ordering::Relaxed);
}

/// 打开：默认停在 Player 页（跟随玩家），清掉菜单和对话框。
pub(crate) fn open(host: &mut dyn ClientHost) {
    if is_open(host)||!host.playing()||recent(host){return}
    GUI_HIDDEN.store(0,Ordering::Relaxed);
    if !host.mod_screen_open(MAP_SCREEN) {
        return;
    }
    *lock(&LAST_TRANSITION)=Some(host.millis());
    let _=ensure_world(host);
    if !view_ready(host){return}
    panel_reset(host);
    let camera = host.camera();
    let mut st = lock(&STATE);
    st.frames = 0;
    st.terrain=Terrain::new();
    st.tab = 0;
    st.tab_page = 0;
    st.selected = None;
    st.drag = None;
    st.chunk_selection=None;
    st.chunk_armed=false;
    st.menu = None;
    st.dialog = None;
    if let Some(mut jump)=st.jump.take(){jump.widgets.set_focus(host,None);}
    st.info = None;
    st.notice = None;
    if let Some(camera) = camera {
        let dim = camera.dimension.clone();
        st.current = dim.clone();
        let cache = st.caches.entry(dim.clone()).or_insert_with(||DimCache::for_dim(&dim));
        // 0.8.5：拖到哪儿就看哪儿——重开地图也停在上次拖到的位置，
        // 只有从来没拖过（或者刚按过「回到玩家」）才回到玩家脚下。
        if cache.follow || !cache.seeded {
            cache.center_x = camera.position[0];
            cache.center_z = camera.position[2];
        }
        cache.seeded = true;
    }
}

/// 请求关闭（按钮 / M / Esc）。
pub(crate) fn request_close() {
    crate::radar::close_menu();
    GUI_HIDDEN.store(0,Ordering::Relaxed);
    export::cancel();
    CLOSE.store(true, Ordering::Relaxed);
}

/// 每 tick 收一次打开 / 关闭请求：换屏幕的动作只能在 `client_tick_pre` 里做。
pub(crate) fn poll_close(host: &mut dyn ClientHost) {
    // 打开：0.10.3 起触屏轻点只记请求，真正开屏幕放到这里。
    if OPEN.swap(false, Ordering::Relaxed) && !CLOSE.load(Ordering::Relaxed) {
        open(host);
    }
    if CLOSE.swap(false, Ordering::Relaxed) {
        OPEN.store(false,Ordering::Relaxed);
        if !is_open(host){return}
        *lock(&LAST_TRANSITION)=Some(host.millis());
        crate::profiles::close(host);
        let _=checkpoint_active(host);
        panel_reset(host);
        host.mod_screen_close(MAP_SCREEN);
        let mut st = lock(&STATE);
        st.frames = 0;
        st.drag = None;
        st.chunk_selection=None;
        st.chunk_armed=false;
        st.menu = None;
        if let Some(mut dialog)=st.dialog.take(){dialog.widgets.set_focus(host,None);}
        if let Some(mut jump)=st.jump.take(){jump.widgets.set_focus(host,None);}
    }
}

/// One bounded native nearby snapshot rather than all-entities + per-entity
/// position reads. Never persist live entities in terrain archives.
pub(crate) fn scan_markers(host: &dyn ClientHost) {
    let cfg=cfg::cfg();
    let Some(camera)=host.camera()else{return};
    let Some(player)=host.local_player()else{return};
    let Some(level)=player.level(host)else{return};
    if level.dimension().id(host).as_deref()!=Some(camera.dimension.as_str()){return}
    let dim=camera.dimension.clone();let mut markers=Vec::new();let mut texture_budget=2;
    let radius=if is_open(host){128.0}else{(cfg::zoom_of(cfg) as f64*92.).clamp(32.,128.)};
    if cfg.mobs{
        let filter=crate::radar::filter(host);
        let nearby=host.client_entities_in_range(level,camera.position,radius,128);
        let columns:Vec<_>=nearby.iter().map(|n|(n.position[0].floor() as i32,n.position[2].floor() as i32)).collect();
        let heights=if filter.surface_only {host.client_surface_heights(&columns,Heightmap::MotionBlockingNoLeaves).ok().filter(|v|v.len()==nearby.len())}else{None};
        for (i,nearby) in nearby.into_iter().enumerate(){
            if markers.len()>=64||host.hook_budget_remaining().is_some_and(|ms|ms<25){break}
            if nearby.position.iter().any(|x|!x.is_finite()){continue}
            let mut id=nearby.kind;
            // Some engine snapshots alias the two cuboid mobs. Prefer the
            // actual entity kind for just these two species, not a guessed skin.
            if matches!(id.as_str(),"minecraft:slime"|"minecraft:magma_cube"){
                if let Some(actual)=host.entity(nearby.id).and_then(|e|e.kind(host)).map(|k|k.id(host)){
                    if matches!(actual.as_str(),"minecraft:slime"|"minecraft:magma_cube"){id=actual;}
                }
            }
            let Some(kind)=crate::radar::group(host,nearby.id,&id)else{continue};
            crate::radar::remember(&id);
            if !filter.allows(&id,kind)||filter.surface_only&&!crate::radar::on_surface(nearby.position[1],heights.as_ref().and_then(|v|v[i])){continue}
            let color=match kind{0=>0xffFF5555,1=>0xffFFD700,3=>0xff66CCFF,_=>0xff55FF55};
            let icon=if kind==3{None}else{crate::radar::mob_icon(host,&id,&mut texture_budget)};
            let label=if kind==1{"玩家".to_string()}else if kind==3{"掉落物".to_string()}else{pretty_entity(&id)};
            markers.push(Marker{x:nearby.position[0],z:nearby.position[2],color,kind,label,icon});
        }
    }
    if let Some(death)=player.last_death_location(host)&&death.dimension().to_string()==dim{
        let pos=death.pos();
        markers.push(Marker{x:pos.x as f64+0.5,z:pos.z as f64+0.5,color:0xffff55ff,kind:4,label:"死亡点".into(),icon:None});
    }
    let mut st=lock(&STATE);st.markers=markers;st.marker_dim=dim;st.marker_at=host.millis();
}
pub(crate) fn clear_radar(){
    let mut st=lock(&STATE);st.markers.clear();st.marker_dim.clear();st.marker_at=0;drop(st);crate::radar::clear();
}

fn check_death_waypoint(host: &dyn ClientHost) {
    let Some(player) = host.local_player() else {
        return;
    };
    let Some(death) = player.last_death_location(host) else {
        return;
    };
    let pos = death.pos();
    let dim = death.dimension().to_string();
    let current_key = (dim.clone(), [pos.x, pos.y, pos.z]);
    let changed = {
        let st = lock(&STATE);
        st.last_death.as_ref() != Some(&current_key)
    };
    if !changed || !waypoints::active_for(host) {
        return;
    }
    if let Some(saved) = waypoints::record_death(
        host,
        [pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5],
        &dim,
    ) {
        let mut st=lock(&STATE);st.last_death=Some(current_key);st.notice = Some((format!("已记录{}", saved), st.frames));
    }
}

/// 0.13.0：原版每 10 tick 全量 scan_markers 太吃性能，改成
/// 地图开着且开启「实体显示」才 2 秒扫一次；死亡点标点每 2 秒独立检查。
pub(crate) fn tick_scan(host: &dyn ClientHost, mobs: bool) {
    if host.local_player().is_none()||!world_ready(host){return}
    let ticks = cfg::ticks();
    if ticks % 40 == 0 {
        check_death_waypoint(host);
    }
    if mobs && cfg::cfg().map && ticks % 8 == 3 {
        scan_markers(host);
    }
    let cfg=cfg::cfg();
    if cfg.map&&ticks%2==0&&!export::active()&&(cfg.record_new||cfg.record_existing) {
        // Acquisition stays in the tick hook even with the map open.
        // Rendering must never call native world sampling.
        let (explore,refresh)=recording_work(cfg.record_new,cfg.record_existing,ticks);
        if explore||refresh {background_map(host,ticks as u64,explore,refresh);}
    }
}
/// Known-cell refresh is less frequent; acquisition yields if refresh does work.
fn recording_work(new:bool,existing:bool,ticks:u32)->(bool,bool){
 (new&&ticks%2==0,existing&&ticks%40==4)
}
fn recorded_sample(level:&Level,key:(i32,i32))->bool{level.cells.get(&key).is_some_and(Cell::recorded)}
#[test]fn known_sample_cannot_enter_acquisition_after_disk_restore(){
 let mut l=Level::new();let a=(1,2);let b=(2,2);let c=(3,2);l.disk_seen.insert(tile_of(a));
 l.cells.insert(a,Cell{color:0xff223344,..Cell::default()});l.cells.insert(b,Cell::default());
 assert!(recorded_sample(&l,a));assert!(!recorded_sample(&l,b));assert!(!recorded_sample(&l,c));
 for k in [a,b,c]{l.mark_missing(k)}
 assert_eq!(l.take_missing(1),vec![b]);l.mark_missing(b);
 assert_eq!(l.take_missing(1),vec![c]);l.mark_missing(c);
 assert_eq!(l.take_missing(1),vec![b]);assert_eq!(l.take_missing(1),vec![c]);
 assert!(l.missing.is_empty()&&l.missing_queue.is_empty());
 l.mark_missing(b);l.mark_missing(b);assert_eq!(l.missing_queue.len(),1);
 l.clear_missing();assert!(l.take_missing(32).is_empty());
}

#[test]fn recording_settings_are_independent(){
 assert_eq!(recording_work(true,true,4),(true,true));
 assert_eq!(recording_work(false,true,4),(false,true));
 assert_eq!(recording_work(true,false,4),(true,false));
 assert_eq!(recording_work(false,false,4),(false,false));
 assert_eq!(recording_work(true,true,8),(true,false));
 assert_eq!(recording_work(true,true,6),(true,false));
 assert_eq!(recording_work(false,true,8),(false,false));
}


// ── 版面：全是屏幕尺寸的纯函数，画和点时用同一套 ──────────────────────

fn bar_h(screen: [f32; 2]) -> f32 {
    (screen[1] * 0.09).clamp(40.0, 80.0)
}

fn map_rect_mode(screen:[f32;2],hidden:bool)->[f32;4]{
    let bottom=if hidden{0.0}else{bar_h(screen)};
    [0.0,0.0,screen[0].max(1.0),(screen[1]-bottom).max(40.0)]
}
fn map_rect(screen:[f32;2])->[f32;4]{map_rect_mode(screen,gui_hidden())}

fn bar_rect(screen: [f32; 2]) -> [f32; 4] {
    let h = bar_h(screen);
    [0.0, screen[1] - h, screen[0].max(1.0), h]
}

/// 0.16.0：所有功能按钮统一 34×22（和原来右边那列按钮一样大），分两排贴着屏幕最左边放；
/// 右上角不再放任何按钮，避免挡住地图和右上角的小地图触摸区。
/// 下标：0 x / 1 W / 2 P / 3 - / 4 + / 5 网格 / 6 洞穴 / 7 层- / 8 层+ / 9 自动 / 10 模式 / 11 史莱姆
fn tool_rect(index: usize) -> [f32; 4] {
    const W: f32 = 34.0;
    const H: f32 = 22.0;
    const GAP: f32 = 4.0;
    let col = (index % 6) as f32;
    let row = (index / 6) as f32;
    [8.0 + col * (W + GAP), 34.0 + row * (H + GAP), W, H]
}

/// 原来右上角那列三个按钮（关闭 / 标点列表 / 回到玩家），现在在左上第一排。
fn side_rects(_screen: [f32; 2]) -> [[f32; 4]; 3] {
    [tool_rect(0), tool_rect(1), tool_rect(2)]
}

/// 左侧第一排：缩小、放大。
fn zoom_rects(_screen: [f32; 2]) -> [[f32; 4]; 2] {
    [tool_rect(3), tool_rect(4)]
}

fn grid_rect(_screen: [f32; 2]) -> [f32; 4] {
    tool_rect(5)
}

/// 0.15.0：洞穴模式「自动」按钮（0.16.0 起和别的按钮同尺寸，在左侧第二排）。
fn auto_layer_rect() -> [f32; 4] {
    tool_rect(9)
}

/// 左侧第二排：着色模式、史莱姆区块叠加层。
fn color_mode_rect() -> [f32; 4] {
    tool_rect(10)
}

fn slime_rect() -> [f32; 4] {
    tool_rect(11)
}

fn layer_toggle_rect() -> [f32; 4] {
    tool_rect(6)
}

fn layer_minus_rect() -> [f32; 4] {
    tool_rect(7)
}

fn layer_plus_rect() -> [f32; 4] {
    tool_rect(8)
}

fn dialog_rect(screen:[f32;2])->[f32;4]{
 let w=(screen[0]-12.).clamp(1.,520.);let h=(screen[1]-12.).clamp(1.,256.);
 [(screen[0]-w)*0.5,(screen[1]-h)*0.5,w,h]
}
fn dialog_y(d:[f32;4],y:f32)->f32{d[1]+y*d[3]/256.}
fn dialog_row(d:[f32;4],x:f32,y:f32,w:f32,h:f32)->[f32;4]{
 [d[0]+x,dialog_y(d,y),w.max(1.),(h*d[3]/256.).max(1.)]
}
#[derive(Clone,Copy)]
struct DialogLayout{rect:[f32;4],name:[f32;4],coords:[[f32;4];3],prev:[f32;4],next:[f32;4],auto:[f32;4],save:[f32;4],cancel:[f32;4]}
fn dialog_widget_rects(screen:[f32;2])->DialogLayout{
 let d=dialog_rect(screen);let pad=8.;let inner=(d[2]-2.*pad).max(1.);let gap=4.;let c=((inner-2.*gap)/3.).max(1.);
 let small=(inner*0.13).clamp(1.,40.);let half=((inner-gap)/2.).max(1.);
 DialogLayout{rect:d,name:dialog_row(d,pad,22.,inner,20.),
 coords:std::array::from_fn(|i|dialog_row(d,pad+i as f32*(c+gap),55.,c,20.)),
 prev:dialog_row(d,pad,86.,small,20.),next:dialog_row(d,pad+inner-small,86.,small,20.),
 auto:dialog_row(d,pad,112.,inner,20.),
 save:dialog_row(d,pad,230.,half,20.),cancel:dialog_row(d,pad+half+gap,230.,half,20.)}
}
fn swatch_rects(d:[f32;4])->[[f32;4];8]{
 let inner=(d[2]-16.).max(1.);let slot=inner/8.;let w=(slot-4.).max(1.).min(32.);
 std::array::from_fn(|i|dialog_row(d,8.+i as f32*slot+(slot-w)*0.5,146.,w,17.))
}
fn icon_button_rects(d:[f32;4])->[[f32;4];8]{
 let gap=4.;let w=((d[2]-16.-3.*gap)/4.).max(1.);
 std::array::from_fn(|i|dialog_row(d,8.+(i%4)as f32*(w+gap),176.+(i/4)as f32*23.,w,20.))
}

fn hit(rect: [f32; 4], point: [f32; 2]) -> bool {
    point[0] >= rect[0]
        && point[1] >= rect[1]
        && point[0] <= rect[0] + rect[2]
        && point[1] <= rect[1] + rect[3]
}

// ── 0.12.0：Xaero 世界地图风格控件；0.13.0 支持自定义维度页签 ─────────

fn is_vanilla_dim(dim: &str) -> bool {
    matches!(
        dim,
        "minecraft:overworld" | "minecraft:the_nether" | "minecraft:the_end"
    )
}

/// 页签列表：第 0 页永远是「玩家」（当前维度），后面是三个原版维度 + 遇到过的自定义维度。
fn all_tab_dims(st: &Maps) -> Vec<String> {
    let mut dims = vec![
        st.current.clone(),
        "minecraft:overworld".to_string(),
        "minecraft:the_nether".to_string(),
        "minecraft:the_end".to_string(),
    ];
    for dim in &st.dims {
        if !dim.is_empty() && !dims.contains(dim) {
            dims.push(dim.clone());
        }
    }
    dims
}

fn view_dim_of(st: &Maps) -> String {
    let dims = all_tab_dims(st);
    dims.get(st.tab as usize)
        .cloned()
        .unwrap_or_else(|| st.current.clone())
}

fn tab_title(index: usize, dim: &str) -> String {
    if index == 0 {
        "玩家".to_string()
    } else {
        match dim {
            "minecraft:overworld" => "主世界".to_string(),
            "minecraft:the_nether" => "下界".to_string(),
            "minecraft:the_end" => "末地".to_string(),
            other => {
                let tail = other.rsplit(':').next().unwrap_or(other);
                let mut chars = tail.chars();
                match chars.next() {
                    Some(first) => {
                        format!("{}{}", first.to_uppercase(), chars.as_str())
                    }
                    None => "维度".to_string(),
                }
            }
        }
    }
}

fn tab_page_for(count: usize, page: usize) -> usize {
    if count <= 4 {
        0
    } else {
        page.min(count - 4)
    }
}

/// 返回当前可见页签的矩形与起始下标。页签超过 4 个时左边留出 ◀、右边留出 ▶。
fn tab_rects(screen: [f32; 2], count: usize, page: usize) -> (Vec<[f32; 4]>, usize) {
    let count = count.max(1);
    let visible = count.min(4);
    let page = tab_page_for(count, page);
    let wide = count > 4;
    let start_x = if wide { 34.0 } else { 8.0 };
    let width = if wide { 56.0 } else { 64.0 };
    let mut out = Vec::with_capacity(visible);
    for slot in 0..visible {
        out.push([start_x + slot as f32 * (width + 4.0), 6.0, width, 22.0]);
    }
    let _ = screen;
    (out, page)
}

fn tab_arrow_rects(screen: [f32; 2], count: usize) -> (Option<[f32; 4]>, Option<[f32; 4]>) {
    if count <= 4 {
        return (None, None);
    }
    let right_x: f32 = 34.0 + 4.0 * (56.0 + 4.0);
    let right = [right_x.min(screen[0] - 30.0), 6.0, 22.0, 22.0];
    (Some([8.0, 6.0, 22.0, 22.0]), Some(right))
}

/// 以 `anchor`（屏幕坐标）为锚点缩放：锚点下的世界坐标保持不动。
fn zoom_cache(cache: &mut DimCache, anchor: Option<[f32; 2]>, area: [f32; 4], factor: f64) {
    let old = cache.scale;
    let new = (old * factor).clamp(MIN_SCALE, MAX_SCALE);
    if (new - old).abs() < 1e-9 {
        return;
    }
    if let Some(point) = anchor {
        let mx = area[0] + area[2] * 0.5;
        let my = area[1] + area[3] * 0.5;
        let wx = cache.center_x + (point[0] - mx) as f64 * old;
        let wz = cache.center_z + (point[1] - my) as f64 * old;
        cache.center_x = wx - (point[0] - mx) as f64 * new;
        cache.center_z = wz - (point[1] - my) as f64 * new;
    }
    cache.scale = new;
}

fn zoom_current(st: &mut Maps, screen: [f32; 2], point: Option<[f32; 2]>, factor: f64) {
    let dim = view_dim_of(st);
    let area = map_rect(screen);
    if let Some(cache) = st.caches.get_mut(&dim) {
        // 跟随玩家时以中心（玩家）缩放；手动拖动后以鼠标位置为锚点缩放。
        let anchor = if cache.follow { None } else { point };
        zoom_cache(cache, anchor, area, factor);
    }
}

fn switch_tab(host: &dyn ClientHost, index: u8) {
    let mut st = lock(&STATE);
    let dims = all_tab_dims(&st);
    if index as usize >= dims.len() {
        return;
    }
    st.tab = index;
    let count = dims.len();
    let index_usize = index as usize;
    if count > 4 {
        if index_usize < st.tab_page {
            st.tab_page = index_usize;
        } else if index_usize >= st.tab_page + 4 {
            st.tab_page = index_usize - 3;
        }
        st.tab_page = st.tab_page.min(count - 4);
    } else {
        st.tab_page = 0;
    }
    st.selected = None;
    st.drag=None;st.chunk_selection=None;st.chunk_armed=false;
    st.menu = None;
    st.info = None;
    let dim = dims[index as usize].clone();
    let live = host
        .camera()
        .is_some_and(|camera| camera.dimension == dim);
    let cache = st.caches.entry(dim.clone()).or_insert_with(||DimCache::for_dim(&dim));
    if live {
        if let Some(camera) = host.camera() {
            cache.center_x = camera.position[0];
            cache.center_z = camera.position[2];
        }
        cache.follow = index == 0;
        cache.seeded = true;
    } else {
        cache.follow = false;
    }
}

fn cycle_tab(host: &dyn ClientHost) {
    let next = {
        let st = lock(&STATE);
        let count = all_tab_dims(&st).len();
        ((st.tab as usize + 1) % count) as u8
    };
    switch_tab(host, next);
}

fn cycle_color_mode() {
    let mut st = lock(&STATE);
    st.color_mode = (st.color_mode + 1) % COLOR_MODES.len() as u8;
    let clock = st.frames;
    st.notice = Some((
        format!("地图着色：{}", COLOR_MODES[st.color_mode as usize]),
        clock,
    ));
}

fn toggle_slime() {
    let mut st = lock(&STATE);
    st.slime = !st.slime;
    let clock = st.frames;
    st.notice = Some((
        if st.slime {
            "史莱姆区块：开（主世界）".to_string()
        } else {
            "史莱姆区块：关".to_string()
        },
        clock,
    ));
}

fn pan_current(st: &mut Maps, dx: f32, dy: f32) {
    let dim = view_dim_of(st);
    if let Some(cache) = st.caches.get_mut(&dim) {
        let scale = cache.scale.max(0.01);
        cache.center_x += dx as f64 * scale;
        cache.center_z += dy as f64 * scale;
        cache.follow = false;
    }
}

fn snap_auto_y(y: f64) -> i32 {
    let base = (y.floor() as i32).clamp(MIN_LAYER_Y,MAX_LAYER_Y);
    ((base + 4).div_euclid(8) * 8).clamp(MIN_LAYER_Y, MAX_LAYER_Y)
}

fn snap_cave_y(y:f64)->i32{
    let base=(y.floor() as i32).clamp(MIN_LAYER_Y,MAX_LAYER_Y);
    ((base+2).div_euclid(4)*4).clamp(MIN_LAYER_Y,MAX_LAYER_Y)
}
fn view_cave(st:&Maps)->CaveView{
    let dim=view_dim_of(st);
    st.caches.get(&dim).map_or_else(||CaveView::for_dim(&dim),|c|c.cave)
}
fn view_cave_mut(st:&mut Maps)->&mut CaveView{
    let dim=view_dim_of(st);
    &mut st.caches.entry(dim.clone()).or_insert_with(||DimCache::for_dim(&dim)).cave
}
fn local_y_for(host:&dyn ClientHost,dim:&str)->Option<f64>{
    host.camera().filter(|c|c.dimension==dim).and_then(|c|
        host.local_player().and_then(|p|p.entity().position(host)).map(|p|p[1]).or(Some(c.position[1])))
}
fn toggle_layer(host: &dyn ClientHost) {
    let mut st=lock(&STATE);
    let y=local_y_for(host,&view_dim_of(&st));
    let cave=view_cave_mut(&mut st);
    cave.mode=match cave.mode{0=>CAVE_FLOOR,CAVE_FLOOR=>1,_=>0};
    cave.observe(y);
    let text=if cave.mode==0{"返回地表模式".to_string()}
        else {format!("{} · {}Y {}", if cave.mode==CAVE_FLOOR{"洞穴地面"}else{"精确切片"},if cave.auto{"自动 "}else{""},cave.y)};
    st.dirty=true;
    st.notice=Some((text,st.frames));
}
fn step_layer(delta:i32){
    let mut st=lock(&STATE);
    let cave=view_cave_mut(&mut st);
    if cave.mode==0{return}
    cave.step(delta);
    let text=format!("Y 层：{}（手动）",cave.y);
    st.dirty=true;
    st.notice=Some((text,st.frames));
}
fn toggle_layer_auto(host:&dyn ClientHost){
    let mut st=lock(&STATE);
    let y=local_y_for(host,&view_dim_of(&st));
    let cave=view_cave_mut(&mut st);
    if cave.mode==0 {cave.mode=CAVE_FLOOR;cave.auto=true;}else{cave.auto=!cave.auto;}
    cave.observe(y);
    let text=if cave.auto{format!("洞穴层自动跟随：开（Y {}）",cave.y)}
        else{format!("洞穴层自动跟随：关（固定在 Y {}）",cave.y)};
    st.dirty=true;
    st.notice=Some((text,st.frames));
}

fn draw_chunk_grid(draw: &mut dyn DrawContext, area: [f32; 4], cx: f64, cz: f64, scale: f64) {
    let [rx, ry, rw, rh] = area;
    let block_px = 16.0 / scale;
    if block_px < 4.0 {
        return;
    }
    let mx = rx + rw * 0.5;
    let my = ry + rh * 0.5;
    let west = cx - (rw * 0.5) as f64 * scale;
    let east = cx + (rw * 0.5) as f64 * scale;
    let north = cz - (rh * 0.5) as f64 * scale;
    let south = cz + (rh * 0.5) as f64 * scale;
    let line = 0x66_FF_FF_FF;
    let first_x = (west / 16.0).ceil() as i64;
    let last_x = (east / 16.0).floor() as i64;
    let first_z = (north / 16.0).ceil() as i64;
    let last_z = (south / 16.0).floor() as i64;
    if last_x - first_x > 256 || last_z - first_z > 256 {
        return;
    }
    for gx in first_x..=last_x {
        let sx = (mx + ((gx as f64 * 16.0 - cx) / scale) as f32).round();
        if sx >= rx && sx <= rx + rw {
            draw.fill([sx, ry, 1.0, rh], line);
        }
    }
    for gz in first_z..=last_z {
        let sy = (my + ((gz as f64 * 16.0 - cz) / scale) as f32).round();
        if sy >= ry && sy <= ry + rh {
            draw.fill([rx, sy, rw, 1.0], line);
        }
    }
}

// ── 0.13.0：着色模式 / 史莱姆区块 / 地图缓存持久化 ─────────────────

fn mix_rgb(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let r = (((a >> 16) & 0xFF) as f32 * (1.0 - t) + ((b >> 16) & 0xFF) as f32 * t) as u32;
    let g = (((a >> 8) & 0xFF) as f32 * (1.0 - t) + ((b >> 8) & 0xFF) as f32 * t) as u32;
    let bl = ((a & 0xFF) as f32 * (1.0 - t) + (b & 0xFF) as f32 * t) as u32;
    0xFF00_0000 | ((r & 0xFF) << 16) | ((g & 0xFF) << 8) | (bl & 0xFF)
}

fn hsv_color(hue: f32, sat: f32, val: f32) -> u32 {
    let h = (hue.rem_euclid(360.0)) / 60.0;
    let c = val * sat;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let m = val - c;
    let (r, g, b) = match h as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let r = ((r + m) * 255.0) as u32;
    let g = ((g + m) * 255.0) as u32;
    let b = ((b + m) * 255.0) as u32;
    0xFF00_0000 | ((r & 0xFF) << 16) | ((g & 0xFF) << 8) | (b & 0xFF)
}

/// 高度着色：低处深蓝/青，中段绿/黄，高处橙红到雪白。
fn height_color(y: i32) -> u32 {
    let t = ((y as f32 + 64.0) / 384.0).clamp(0.0, 1.0);
    if t < 0.30 {
        mix_rgb(0x1E_3A_8A, 0x2E_9E_4F, t / 0.30)
    } else if t < 0.52 {
        mix_rgb(0x2E_9E_4F, 0xE2_C2_3E, (t - 0.30) / 0.22)
    } else if t < 0.72 {
        mix_rgb(0xE2_C2_3E, 0xD9_6A_2B, (t - 0.52) / 0.20)
    } else if t < 0.90 {
        mix_rgb(0xD9_6A_2B, 0xA8_3C_3C, (t - 0.72) / 0.18)
    } else {
        mix_rgb(0xA8_3C_3C, 0xF2_F2_F2, (t - 0.90) / 0.10)
    }
}

fn light_color(light: u8) -> u32 {
    let t = light.min(15) as f32 / 15.0;
    mix_rgb(0x10_18_30, 0xFF_F2_B8, t)
}

/// 群系配色：常见群系给固定色，其余按 id 稳定映射到色相。
pub(crate) fn biome_color(id: &str) -> u32 {
    let key = id.strip_prefix("minecraft:").unwrap_or(id);
    match key {
        "ocean" | "deep_ocean" | "warm_ocean" | "lukewarm_ocean" => 0xFF_2B_62_C4,
        "cold_ocean" | "deep_cold_ocean" | "frozen_ocean" | "deep_frozen_ocean" => 0xFF_3D_7C_D8,
        "river" | "frozen_river" => 0xFF_3E_86_D6,
        "plains" | "sunflower_plains" => 0xFF_7C_C8_58,
        "meadow" => 0xFF_86_C8_62,
        "forest" | "flower_forest" | "birch_forest" | "old_growth_birch_forest" => 0xFF_3E_8E_46,
        "dark_forest" => 0xFF_2E_73_3A,
        "jungle" | "sparse_jungle" | "bamboo_jungle" => 0xFF_2E_A8_3A,
        "taiga" | "old_growth_pine_taiga" | "old_growth_spruce_taiga" => 0xFF_4E_82_6A,
        "snowy_taiga" | "snowy_plains" | "snowy_beach" | "frozen_peaks" | "jagged_peaks" | "ice_spikes" => 0xFF_DCEC_F5,
        "desert" | "beach" => 0xFF_E6_D8_8C,
        "savanna" | "windswept_savanna" => 0xFF_B0_B8_4A,
        "badlands" | "eroded_badlands" | "wooded_badlands" => 0xFF_D2_7C_4A,
        "swamp" | "mangrove_swamp" => 0xFF_5A_6E_3E,
        "mushroom_fields" => 0xFF_A0_64_B8,
        "cherry_grove" => 0xFF_E8_9A_BE,
        "stony_peaks" | "stony_shore" | "windswept_gravelly_hills" | "windswept_hills" | "gravelly_mountains" => 0xFF_8A_8E_94,
        "dripstone_caves" | "lush_caves" => 0xFF_5E_9E_8E,
        "nether_wastes" | "crimson_forest" | "warped_forest" | "soul_sand_valley" | "basalt_deltas" => 0xFF_A8_40_40,
        "the_end" | "end_barrens" | "end_highlands" | "end_midlands" | "small_end_islands" => 0xFF_D8_D0_78,
        _ => {
            let hash = key.bytes().fold(2166136261u32, |h, b| {
                (h ^ b as u32).wrapping_mul(16777619)
            });
            hsv_color((hash % 360) as f32, 0.45, 0.78)
        }
    }
}

fn mode_cell_color(cell: &Cell, mode: u8) -> u32 {
    if cell.color == 0 {
        return 0;
    }
    match mode {
        1 => height_color(cell.y.max(cell.top)),
        2 => {
            if cell.biome != 0 {
                cell.biome
            } else {
                cell.color
            }
        }
        3 => light_color(cell.sky_light.max(cell.block_light)),
        _ => cell.shaded,
    }
}

// ── 史莱姆区块（Java Random nextInt(10)==0） ───────────────────────

fn java_next_int(seed: &mut i64, bound: i32) -> i32 {
    let mut s = (*seed ^ 0x5DEECE66D) & ((1i64 << 48) - 1);
    loop {
        s = s.wrapping_mul(0x5DEECE66D).wrapping_add(0xB) & ((1i64 << 48) - 1);
        let bits = (s >> 17) as i32;
        let val = bits % bound;
        if bits.wrapping_sub(val).wrapping_add(bound - 1) >= 0 {
            *seed = s;
            return val;
        }
    }
}

fn is_slime_chunk(world_seed: i64, cx: i32, cz: i32) -> bool {
    let x = cx as i64;
    let z = cz as i64;
    let mut s = world_seed
        .wrapping_add(x.wrapping_mul(x).wrapping_mul(4987142))
        .wrapping_add(x.wrapping_mul(5947611))
        .wrapping_add(z.wrapping_mul(z).wrapping_mul(4392871))
        .wrapping_add(z.wrapping_mul(389711))
        ^ 987234911i64;
    java_next_int(&mut s, 10) == 0
}

fn draw_slime_chunks(
    draw: &mut dyn DrawContext,
    area: [f32; 4],
    cx: f64,
    cz: f64,
    scale: f64,
    seed: i64,
) {
    let [rx, ry, rw, rh] = area;
    let mx = rx + rw * 0.5;
    let my = ry + rh * 0.5;
    let west = cx - (rw * 0.5) as f64 * scale;
    let east = cx + (rw * 0.5) as f64 * scale;
    let north = cz - (rh * 0.5) as f64 * scale;
    let south = cz + (rh * 0.5) as f64 * scale;
    let first_x = (west / 16.0).floor() as i64;
    let last_x = (east / 16.0).floor() as i64;
    let first_z = (north / 16.0).floor() as i64;
    let last_z = (south / 16.0).floor() as i64;
    if last_x - first_x > 80 || last_z - first_z > 80 || last_x < first_x || last_z < first_z {
        return;
    }
    for chunk_x in first_x..=last_x {
        for chunk_z in first_z..=last_z {
            if !is_slime_chunk(seed, chunk_x as i32, chunk_z as i32) {
                continue;
            }
            let x0 = mx + ((chunk_x as f64 * 16.0 - cx) / scale) as f32;
            let z0 = my + ((chunk_z as f64 * 16.0 - cz) / scale) as f32;
            let size = (16.0 / scale) as f32;
            let x1 = x0 + size;
            let y1 = z0 + size;
            let left = x0.max(rx);
            let top = z0.max(ry);
            let right = x1.min(rx + rw);
            let bottom = y1.min(ry + rh);
            if right <= left || bottom <= top {
                continue;
            }
            draw.fill([left, top, right - left, bottom - top], 0x66_3C_E0_3C);
            if size >= 6.0 {
                draw.fill([left, top, right - left, 1.0], 0xCC_3C_E0_3C);
                draw.fill([left, top, 1.0, bottom - top], 0xCC_3C_E0_3C);
            }
        }
    }
}

// ── 持久化地图缓存（按存档/服务器分文件） ───────────────────────────

pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 1469598103934665603u64;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(1099511628211);
    }
    hash
}

fn compact_key(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(36)
        .collect();
    if clean.trim_matches('_').is_empty() {
        "world".to_string()
    } else {
        clean
    }
}

fn cache_file_name(world_key: &str) -> String {
    // Hash the complete stable world key, including its distinguishing suffix;
    // applying compact_key again used to truncate it after 36 characters.
    format!("mapcache_{:016x}.bin",fnv1a(world_key.as_bytes()))
}
fn safe_legacy_cache_name(world_key:&str)->Option<String>{
    // A truncated legacy path is ambiguous between saves sharing a prefix.
    // Leave that file intact instead of loading or overwriting unknown terrain.
    (compact_key(world_key)==world_key).then(||format!("mapcache_{}.bin",world_key))
}

pub(crate) fn base_world_key(host: &dyn ClientHost) -> String {
    if let Some(server) = host.client_session().client_server() {
        if let Some(folder) = server.save_folder.filter(|s|!s.trim().is_empty()) {
            let hash = fnv1a(folder.as_bytes());
            return format!("sp_{}_{:08x}", compact_key(&folder), hash as u32);
        }
        if let Some(address) = server.address.filter(|s|!s.trim().is_empty()) {
            return format!("mp_{:016x}", fnv1a(address.as_bytes()));
        }
        // A display name is not a unique identity (two saves may share it).
        // Unidentified local/memory connections must not share a default archive.
    }
    String::new()
}
pub(crate) fn compute_world_key(host:&dyn ClientHost)->String{
    crate::profiles::effective_key(host,&base_world_key(host))
}

struct CacheReader<'a> {
    data: &'a [u8],
    pos: usize,
    ok: bool,
}

impl<'a> CacheReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            ok: true,
        }
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if !self.ok || self.pos.checked_add(n)? > self.data.len() {
            self.ok = false;
            return None;
        }
        let slice = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Some(slice)
    }
    fn u8(&mut self) -> u8 {
        self.take(1).map_or(0, |b| b[0])
    }
    fn u32(&mut self) -> u32 {
        self.take(4)
            .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn i32(&mut self) -> i32 {
        self.u32() as i32
    }
    fn f64(&mut self) -> f64 {
        self.take(8).map_or(0.0, |b| {
            f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
        })
    }
    fn string(&mut self) -> String {
        let len = self.u32() as usize;
        if len > 4096 {
            self.ok = false;
            return String::new();
        }
        let Some(b)=self.take(len) else{return String::new()};
        match std::str::from_utf8(b){Ok(x)=>x.to_owned(),Err(_)=>{self.ok=false;String::new()}}
    }
}

fn recompute_shading(level: &mut Level, key: LevelKey) {
    let keys: Vec<(i32, i32)> = level.cells.keys().collect();
    let mut changed=false;
    for grid_key in keys {
        let Some(cell) = level.cells.get(&grid_key).copied() else {
            continue;
        };
        if cell.color == 0 {
            continue;
        }
        let shade = shade_of(level, key, grid_key, cell.y, cell.top);
        if let Some(target) = level.cells.get_mut(&grid_key) {
            let shaded=shade_color(cell.color,shade);changed|=target.shaded!=shaded;target.shaded=shaded;
        }
    }
    if changed{level.revision=level.revision.wrapping_add(1);}
}

// Version 3 is a bounded, atomic write-ahead checkpoint, not a lossy terrain
// snapshot. The old NCLRMAP2 file remains untouched for migration. A checkpoint
// containing pixels is replayed to region files before any newer samples are
// accepted or the checkpoint is replaced with metadata-only state.
fn state_file_name(world_key: &str) -> String {
    format!("mapstate_{:016x}.bin", fnv1a(world_key.as_bytes()))
}
const STATE_MAGIC_V3: &[u8;8] = b"NCLRMAP3";
const STATE_MAGIC_V4: &[u8;8] = b"NCLRMAP4";
const STATE_MAGIC: &[u8;8] = b"NCLRMAP5";
const MAX_ARCHIVE_DIMS: usize = 256;
const MAX_ARCHIVE_LEVELS: usize = MAX_LEVELS + 4;
const MAX_CHECKPOINT_CELLS: usize = 32_768;
const BACKPRESSURE_CELLS: usize = 24_000;

fn dirty_pixels(caches: &HashMap<String, DimCache>) -> usize {
    caches.values().flat_map(|c| c.levels.values()).map(|l| l.dirty_cells.len()).sum()
}
fn put_string(out: &mut Vec<u8>, value: &str) -> Option<()> {
    if value.len() > 4096 { return None; }
    out.extend_from_slice(&(value.len() as u32).to_le_bytes());
    out.extend_from_slice(value.as_bytes()); Some(())
}
fn encode_checkpoint(world: &str, caches: &HashMap<String, DimCache>) -> Option<Vec<u8>> {
    if caches.len() > MAX_ARCHIVE_DIMS || dirty_pixels(caches) > MAX_CHECKPOINT_CELLS { return None; }
    let mut out=Vec::new(); out.extend_from_slice(STATE_MAGIC); put_string(&mut out,world)?;
    out.extend_from_slice(&(caches.len() as u32).to_le_bytes());
    for (dim,cache) in caches {
        put_string(&mut out,dim)?;
        for v in [cache.center_x,cache.center_z,cache.scale] {out.extend_from_slice(&v.to_le_bytes());}
        out.push(u8::from(cache.follow));
        // V5 preserves the V4 view layout and adds the separately keyed floor mode.
        // Existing terrain regions and exact world key remain unchanged.
        if cache.cave.mode>CAVE_FLOOR || !(MIN_LAYER_Y..=MAX_LAYER_Y).contains(&cache.cave.y){return None}
        out.push(cache.cave.mode);out.push(u8::from(cache.cave.auto));out.extend_from_slice(&cache.cave.y.to_le_bytes());
        let levels:Vec<_>=cache.levels.iter().filter(|(_,l)|!l.dirty_cells.is_empty()).collect();
        if levels.len()>MAX_ARCHIVE_LEVELS{return None}
        out.extend_from_slice(&(levels.len() as u32).to_le_bytes());
        for (&(q,mode,y),level) in levels {
            if mode>CAVE_FLOOR{return None}
            out.extend_from_slice(&q.to_le_bytes());out.push(mode);out.extend_from_slice(&y.to_le_bytes());
            // Every dirty coordinate must have an actual recorded sample. Do not
            // claim checkpoint success if any tracked coordinate is missing.
            out.extend_from_slice(&(level.dirty_cells.len() as u32).to_le_bytes());
            for &k in &level.dirty_cells {
                let cell=level.cells.get(&k).filter(|c|c.recorded())?;
                if cell.confirmed_empty&&level.legacy_cells.contains(&k){return None}
                for v in [k.0 as u32,k.1 as u32,cell.y as u32,cell.top as u32,cell.color,cell.biome] {out.extend_from_slice(&v.to_le_bytes());}
                out.push(cell.disk_sky());out.push(cell.block_light.min(15));out.push(u8::from(level.legacy_cells.contains(&k)));
            }
        }
    }
    Some(out)
}

fn decode_checkpoint(bytes:&[u8],world:&str,legacy:bool)->Option<HashMap<String,DimCache>> {
    let mut r=CacheReader::new(bytes);
    let signature=r.take(8)?;
    let v5=!legacy&&signature==STATE_MAGIC;
    let v4=!legacy&&signature==STATE_MAGIC_V4;
    let max_mode=if v5{CAVE_FLOOR}else{1};
    if legacy {if signature!=CACHE_MAGIC{return None}}
    else if !v4&&!v5&&signature!=STATE_MAGIC_V3{return None}
    if !legacy && r.string()!=world { return None; }
    let dim_count=r.u32() as usize;
    if dim_count>MAX_ARCHIVE_DIMS{return None}
    let mut loaded=HashMap::new();let mut total=0usize;
    for _ in 0..dim_count {
        let dim=r.string();let center_x=r.f64();let center_z=r.f64();let scale=r.f64();let follow=r.u8();
        let cave=if v4||v5{
            let mode=r.u8();let auto=r.u8();let y=r.i32();
            if !r.ok||mode>max_mode||auto>1||!(MIN_LAYER_Y..=MAX_LAYER_Y).contains(&y){return None}
            CaveView{mode,y,auto:auto==1}
        }else{CaveView::for_dim(&dim)};
        let level_count=r.u32() as usize;
        // Never truncate the declared count: consuming fewer records would
        // cause the next dimension to be interpreted as terrain bytes.
        if dim.is_empty()||loaded.contains_key(&dim)||!center_x.is_finite()||!center_z.is_finite()||!scale.is_finite()||follow>1||level_count>MAX_ARCHIVE_LEVELS{return None}
        let mut cache=DimCache::for_dim(&dim);cache.cave=cave;cache.center_x=center_x;cache.center_z=center_z;cache.scale=scale.clamp(MIN_SCALE,MAX_SCALE);cache.follow=follow==1;cache.seeded=true;
        for _ in 0..level_count {
            let q=r.i32();let mode=r.u8();let layer_y=r.i32();let count=r.u32() as usize;
            let key=layer_key(q,mode,layer_y);
            if q<=0||q>4096||mode>max_mode||cache.levels.contains_key(&key){return None}
            total=total.checked_add(count)?;
            // Historical writer capped the whole file at 120,000 pixels. Current
            // writer caps the pending journal separately, not explored terrain.
            if total>if legacy{CACHE_CELL_CAP}else{MAX_CHECKPOINT_CELLS}{return None}
            let mut level=Level::new();
            for _ in 0..count {
                let k=(r.i32(),r.i32());let mut cell=Cell{y:r.i32(),top:r.i32(),color:r.u32(),shaded:0,biome:r.u32(),..Cell::default()};
                let sky=r.u8();cell.block_light=r.u8().min(15);
                let source=if legacy{1}else{r.u8()};
                cell.decode_sky(sky,v5&&source==0);
                if !r.ok||source>1||k.0.abs_diff(0)>30_001_000||k.1.abs_diff(0)>30_001_000||cell.y.abs_diff(0)>100_000||cell.top.abs_diff(0)>100_000||level.cells.contains_key(&k){return None}
                if cell.recorded() {
                    level.put_cell(k,cell);level.dirty_cells.insert(k);level.dirty_tiles.insert(tile_of(k));
                    if source==1{level.legacy_cells.insert(k);}
                }
            }
            if !level.cells.is_empty(){recompute_shading(&mut level,key);cache.levels.insert(key,level);}
        }
        loaded.insert(dim,cache);
    }
    if !r.ok||r.pos!=bytes.len(){return None}
    Some(loaded)
}

// NotFound is the only error that permits creating a new archive. A transient
// read error or a corrupt existing file must never be replaced with empty data.
fn optional_file(files:&dyn ConfigFiles,name:&str)->Result<Option<Vec<u8>>,String>{
    let path=ConfigPath::new(name).map_err(|e|e.to_string())?;
    match files.read(&path){Ok(b)=>Ok(Some(b)),Err(ConfigFileError::NotFound)=>Ok(None),Err(e)=>Err(e.to_string())}
}
fn load_archive(files:&dyn ConfigFiles,world:&str)->Result<(HashMap<String,DimCache>,bool),String>{
    if let Some(b)=optional_file(files,&state_file_name(world))?{
        let caches=decode_checkpoint(&b,world,false).ok_or_else(||"地图检查点损坏".to_string())?;
        let replay=dirty_pixels(&caches)>0;return Ok((caches,replay))
    }
    let mut bytes=optional_file(files,&cache_file_name(world))?;
    if bytes.is_none(){if let Some(name)=safe_legacy_cache_name(world){bytes=optional_file(files,&name)?;}}
    if let Some(b)=bytes{
        let caches=decode_checkpoint(&b,world,true).ok_or_else(||"旧版地图快照损坏".to_string())?;
        // Even an empty old archive is finalized with a version-3 marker.
        return Ok((caches,true))
    }
    Ok((HashMap::new(),false))
}
fn load_cache(host:&dyn ClientHost,world:&str){
    let result=load_archive(host.data_files(),world);
    let mut st=lock(&STATE);
    if st.world_key!=world{return}
    match result{
        Ok((caches,replay))=>{
            st.dims=caches.keys().filter(|d|!is_vanilla_dim(d)).cloned().collect();st.dims.sort();
            st.caches=caches;st.recovering=replay;st.storage_blocked=false;st.save_error=false;
        }
        Err(_)=>{st.storage_blocked=true;st.save_error=true;}
    }
}
fn write_checkpoint(files:&dyn ConfigFiles,world:&str,caches:&HashMap<String,DimCache>)->bool{
    let Some(bytes)=encode_checkpoint(world,caches)else{return false};
    let Ok(path)=ConfigPath::new(&state_file_name(world))else{return false};
    files.write(&path,&bytes).is_ok()
}
// When a checkpoint already exists and is being replayed, it remains the source
// of truth. Do not overwrite it with a partial replay: a crash can safely replay
// the original idempotently because no live sampling has been allowed.
fn checkpoint_active(host:&dyn ClientHost)->bool{
    let mut st=lock(&STATE);
    if st.world_key.is_empty()||st.recovering||st.storage_blocked{return true}
    let pending=dirty_pixels(&st.caches)>0;
    if !st.dirty&&!pending{return true}
    let ok=write_checkpoint(host.data_files(),&st.world_key,&st.caches);
    st.save_error=!ok;
    if ok{st.dirty=false;st.recovering=pending;}
    ok
}
fn finish_recovery(host:&dyn ClientHost){
    let mut st=lock(&STATE);
    if !st.recovering||st.storage_blocked||dirty_pixels(&st.caches)>0{return}
    let ok=write_checkpoint(host.data_files(),&st.world_key,&st.caches);
    st.save_error=!ok;
    if ok{st.recovering=false;st.dirty=false;}
}
// Called by lifecycle hooks even if the full-screen map was never opened.
pub(crate) fn checkpoint_lifecycle(host:&dyn ClientHost){OPEN.store(false,Ordering::Relaxed);CLOSE.store(false,Ordering::Relaxed);OPEN_KEY_LATCH.store(false,Ordering::Relaxed);*lock(&LAST_TRANSITION)=None;cancel_world_actions();cancel_jump(&mut lock(&STATE),host);let _=checkpoint_active(host);}
pub(crate) fn checkpoint_for_profile(host:&dyn ClientHost)->bool{export::cancel();checkpoint_active(host)}

/// A checkpoint being replayed/flushed must not turn an already confirmed
/// archive into a missing archive. Only recording/unsafe operations pause;
/// cached pixels, position and browsing controls are still available.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum ArchiveAccess{Unavailable,ReadOnly,Ready}
fn archive_access(observed:&str,cached:&str,blocked:bool,recovering:bool)->ArchiveAccess{
    if observed.is_empty()||observed!=cached||blocked{ArchiveAccess::Unavailable}
    else if recovering{ArchiveAccess::ReadOnly}else{ArchiveAccess::Ready}
}
fn view_access(host:&dyn ClientHost)->ArchiveAccess{
    let key=compute_world_key(host);let st=lock(&STATE);
    archive_access(&key,&st.world_key,st.storage_blocked,st.recovering)
}
fn view_ready(host:&dyn ClientHost)->bool{view_access(host)!=ArchiveAccess::Unavailable}
pub(crate) fn confirmed_archive(host:&dyn ClientHost)->Option<String>{
    let key=compute_world_key(host);let st=lock(&STATE);
    (archive_access(&key,&st.world_key,st.storage_blocked,st.recovering)==ArchiveAccess::Ready).then_some(key)
}
pub(crate) fn cached_archive(host:&dyn ClientHost)->Option<String>{
    let key=compute_world_key(host);let st=lock(&STATE);
    (archive_access(&key,&st.world_key,st.storage_blocked,st.recovering)!=ArchiveAccess::Unavailable).then_some(key)
}
fn world_ready(host:&dyn ClientHost)->bool{confirmed_archive(host).is_some()}
fn cancel_world_actions(){
    export::cancel();
    {let mut st=lock(&STATE);st.drag=None;st.chunk_selection=None;st.chunk_armed=false;
      if st.menu.as_ref().is_some_and(|m|m.chunk_range.is_some()){st.menu=None;}}
    *lock(&PENDING_TP)=None;*lock(&LANDING)=None;
    lock(&PANEL_TOGGLE).clear();lock(&PANEL_ROWS).clear();
}
/// Resolve on every client tick, not just every twentieth tick: a new world can
/// render/scan before the next periodic check. Never discard memory until the
/// pending pixels have an acknowledged atomic checkpoint.
pub(crate) fn ensure_world(host:&dyn ClientHost)->bool{
    let key=compute_world_key(host);
    {let st=lock(&STATE);if st.world_key==key{return !key.is_empty()&&!st.storage_blocked&&!st.recovering}}
    // An unavailable session/level identity is not evidence that the player
    // chose another archive. Keep the durable old scope in memory without
    // sampling or showing it until the same identity is confirmed again.
    if key.is_empty(){cancel_world_actions();let _=checkpoint_active(host);return false}
    cancel_world_actions();
    if !checkpoint_active(host){return false}
    {
        let mut st=lock(&STATE);
        st.caches.clear();st.dims.clear();st.tab=0;st.tab_page=0;st.selected=None;st.menu=None;st.info=None;if let Some(mut dialog)=st.dialog.take(){dialog.widgets.set_focus(host,None);}if let Some(mut jump)=st.jump.take(){jump.widgets.set_focus(host,None);}st.drag=None;st.chunk_selection=None;st.chunk_armed=false;st.markers.clear();st.marker_dim.clear();st.marker_at=0;st.last_death=None;st.current.clear();st.frames=0;st.terrain=Terrain::new();st.dirty=false;st.recovering=false;st.storage_blocked=false;st.save_error=false;st.flush_cursor=0;st.world_key=key.clone();
    }
    panel_reset(host);
    if key.is_empty(){return false}
    load_cache(host,&key);
    world_ready(host)
}
fn flush_due(ticks:u32,recovering:bool,urgent:bool)->bool{
    recovering||if urgent{ticks%2==1}else{ticks%FLUSH_INTERVAL==1}
}
pub(crate) fn persist_tick(host:&mut dyn ClientHost){
    let ticks=cfg::ticks();let ready=ensure_world(host);
    if export::active()&&!export::preparing(){if ready{export::tick(host);return}else{export::cancel();}}
    if ticks%40==0 {let archive=compute_world_key(host);wc::observe(host,&archive);}
    let (key,blocked,recovering,urgent)={let st=lock(&STATE);(st.world_key.clone(),st.storage_blocked,st.recovering,dirty_pixels(&st.caches)>=BACKPRESSURE_CELLS/2)};
    if !key.is_empty(){
        if blocked&&ticks%40==0&&compute_world_key(host)==key{load_cache(host,&key);}
        // Keep normal tile IO on odd ticks, apart from even-tick terrain work.
        // Recovery is exclusive and must keep draining even when recording pauses.
        if flush_due(ticks,recovering,urgent){flush_tiles(host,&key,1);}
        finish_recovery(host);
    }
    if ticks%4==3{trim_global(&mut lock(&STATE));}
    if ticks!=0&&ticks%600==0{let _=checkpoint_active(host);}
    if export::preparing(){export::prepare_tick(host);}
}

/// 面板里的行高，画和点都得一样。
const ROW_H: f32 = 22.0;

// 0.6.3：`tab_dim` / `tab_of_dim` 一起删了——没有页签，也没有拖动改视野，
// 地图只画 `st.current` 这一维、并且永远以玩家为中心。

fn dimension_name(dim: &str) -> &str {
    match dim {
        "minecraft:overworld" => "主世界",
        "minecraft:the_nether" => "下界",
        "minecraft:the_end" => "末地",
        other => other,
    }
}

/// 原版生物群系的中文名（按游戏里的常用译名）。没收录的走 `pretty_biome` 的英文回退。
const BIOMES: [(&str, &str); 91] = [
    ("ocean", "海洋"),
    ("plains", "平原"),
    ("sunflower_plains", "向日葵平原"),
    ("snowy_plains", "雪原"),
    ("snowy_tundra", "雪原"),
    ("desert", "沙漠"),
    ("desert_hills", "沙漠丘陵"),
    ("badlands", "恶地"),
    ("eroded_badlands", "侵蚀恶地"),
    ("wooded_badlands", "疏林恶地"),
    ("modified_badlands_plateau", "恶地高原"),
    ("savanna", "热带草原"),
    ("savanna_plateau", "热带草原高原"),
    ("windswept_savanna", "风蚀热带草原"),
    ("windswept_savanna_plateau", "风蚀热带草原高原"),
    ("shattered_savanna", "破碎热带草原"),
    ("shattered_savanna_plateau", "破碎热带草原高原"),
    ("forest", "森林"),
    ("flower_forest", "繁花森林"),
    ("birch_forest", "桦木森林"),
    ("old_growth_birch_forest", "原始桦木森林"),
    ("birch_forest_hills", "桦木森林丘陵"),
    ("dark_forest", "黑森林"),
    ("wooded_hills", "森林丘陵"),
    ("taiga", "针叶林"),
    ("taiga_hills", "针叶林丘陵"),
    ("snowy_taiga", "雪针叶林"),
    ("snowy_taiga_hills", "雪针叶林丘陵"),
    ("old_growth_pine_taiga", "原始松针叶林"),
    ("old_growth_spruce_taiga", "原始云杉针叶林"),
    ("giant_tree_taiga", "巨型针叶林"),
    ("giant_tree_taiga_hills", "巨型针叶林丘陵"),
    ("mountains", "山地"),
    ("mountain_edge", "山地边缘"),
    ("windswept_hills", "风蚀山地"),
    ("windswept_forest", "风蚀森林"),
    ("windswept_gravelly_hills", "风蚀砾石山地"),
    ("modified_gravelly_mountains", "砾石山地"),
    ("meadow", "草甸"),
    ("grove", "树林"),
    ("snowy_slopes", "雪山坡"),
    ("jagged_peaks", "锯齿山峰"),
    ("frozen_peaks", "冰封山峰"),
    ("stony_peaks", "石质山峰"),
    ("snowy_mountains", "雪山"),
    ("jungle", "丛林"),
    ("jungle_hills", "丛林丘陵"),
    ("jungle_edge", "丛林边缘"),
    ("modified_jungle", "繁茂丛林"),
    ("modified_jungle_edge", "繁茂丛林边缘"),
    ("sparse_jungle", "稀疏丛林"),
    ("bamboo_jungle", "竹丛林"),
    ("bamboo_jungle_hills", "竹丛林丘陵"),
    ("mangrove_swamp", "红树沼泽"),
    ("swamp", "沼泽"),
    ("cherry_grove", "樱花树林"),
    ("pale_garden", "苍白花园"),
    ("mushroom_fields", "蘑菇地"),
    ("mushroom_field_shore", "蘑菇地海岸"),
    ("beach", "海滩"),
    ("snowy_beach", "雪滩"),
    ("stone_shore", "石岸"),
    ("river", "河流"),
    ("frozen_river", "冻河"),
    ("ice_spikes", "冰刺之地"),
    ("warm_ocean", "暖水海洋"),
    ("lukewarm_ocean", "温水海洋"),
    ("cold_ocean", "冷水海洋"),
    ("frozen_ocean", "冻洋"),
    ("deep_ocean", "深海"),
    ("deep_warm_ocean", "暖水深海"),
    ("deep_lukewarm_ocean", "温水深海"),
    ("deep_cold_ocean", "冷水深海"),
    ("deep_frozen_ocean", "冻深海"),
    ("dripstone_caves", "钟乳石洞穴"),
    ("lush_caves", "繁茂洞穴"),
    ("deep_dark", "深暗之域"),
    ("nether_wastes", "下界荒地"),
    ("soul_sand_valley", "灵魂沙峡谷"),
    ("crimson_forest", "绯红森林"),
    ("warped_forest", "诡异森林"),
    ("basalt_deltas", "玄武岩三角洲"),
    ("the_end", "末地"),
    ("end_highlands", "末地高地"),
    ("end_midlands", "末地中部"),
    ("end_barrens", "末地荒地"),
    ("small_end_islands", "末地小型岛屿"),
    ("the_void", "虚空"),
    ("grove_hills", "树林丘陵"),
    ("frozen_peaks_hills", "冰封山峰丘陵"),
    ("legacy_frozen_ocean", "旧版冻洋"),
];

/// `minecraft:windswept_hills` → `风蚀山地`；没收录的 → `Windswept Hills`。
fn pretty_biome(id: &str) -> String {
    let name = id.rsplit(':').next().unwrap_or(id);
    if let Some((_, zh)) = BIOMES.iter().find(|(key, _)| *key == name) {
        return (*zh).to_string();
    }
    name.split('_')
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn pretty_entity(id: &str) -> String {
    let name = id.rsplit(':').next().unwrap_or(id);
    name.split('_')
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn biome_at(host: &dyn ClientHost, pos: [i32; 3]) -> String {
    let Some(player) = host.local_player() else {
        return "—".to_string();
    };
    let Some(level) = player.level(host) else {
        return "—".to_string();
    };
    match level.client_biome(host, pos) {
        Some(id) => pretty_biome(id.as_str()),
        None => "—".to_string(),
    }
}

/// 主世界 ↔ 下界的坐标换算（1:8），末地没有对应。
fn destination(world:[i32;3],dim:&str,archive:&str)->Option<(i32,i32)>{
 wc::portal_block(world,dim,archive)
}

// ── 画 ───────────────────────────────────────────────────────────

pub(crate) fn draw(host: &dyn ClientHost, event: &mut ScreenRenderPostEvent<'_>) {
    if !is_open(host) {
        return;
    }
    let mouse = event.screen.mouse;
    let draw = &mut *event.draw;
    let screen = draw.size();
    *lock(&LAST_SCREEN) = screen;
    let access=view_access(host);
    if access==ArchiveAccess::Unavailable{
        GUI_HIDDEN.store(0,Ordering::Relaxed);
        cancel_jump(&mut lock(&STATE),host);
        draw.fill([0.,0.,screen[0],screen[1]],0xF0000000);
        let hint=if crate::profiles::needs_choice(host){"请选择当前维度的地图档案，确认前不会记录地形"}else if lock(&STATE).save_error{"地图档案未完成保存，已暂停采集保护旧数据"}else{"正在切换或恢复地图档案…"};
        draw.text(hint,[(screen[0]-draw.text_width(hint))*0.5,screen[1]*0.5],GOLD,true);
        let close=side_rects(screen)[0];let _=draw.widget_button(close,&Text::literal("关闭"),true,false);
        let _=draw.widget_button(tool_rect(12),&Text::literal("地图"),true,false);
        if export::active(){let _=draw.widget_button(tool_rect(14),&Text::literal("取消"),true,true);}
        crate::profiles::draw(host,draw,screen,mouse);crate::radar::draw_menu(host,draw,screen);return
    }
    // 0.6.4：自检用。整帧（采样 + 贴图 + 文字）花了多少毫秒，直接写在屏幕左下角。
    let t0 = host.millis();
    let Some(camera) = host.camera() else {
        return;
    };
    if camera.dimension!=crate::profiles::recording_dim(host){return}
    let cfg = cfg::cfg();
    let hidden=gui_hidden();
    let area = map_rect_mode(screen,hidden);
    let [rx, ry, rw, rh] = area;
    let mx = rx + rw * 0.5;
    let my = ry + rh * 0.5;

    let cam = camera.position;
    let mut st = lock(&STATE);
    st.current = camera.dimension.clone();
    if !is_vanilla_dim(&st.current) && !st.dims.contains(&st.current) {
        let current_dim = st.current.clone();
        st.dims.push(current_dim);
    }
    let tab_count = all_tab_dims(&st).len();
    st.tab_page = tab_page_for(tab_count, st.tab_page);
    // 0.12.0：顶部四页标签。玩家页跟随当前维度并跟着玩家；主世界 / 下界 / 末地页
    // 可以切过去看这一维之前采过的地图（只有当前维度继续实时采样）。
    let view_dim = view_dim_of(&st);
    let live = view_dim == st.current;
    {
        let cache = st.caches.entry(view_dim.clone()).or_insert_with(||DimCache::for_dim(&view_dim));
        // 0.8.0：拖过地图就停在拖动的位置（手指滑动看周围），没拖过才一直跟着玩家。
        if live && cache.follow {
            if let Some(pos)=host.local_player().and_then(|p|p.entity().position(host)){
                cache.center_x=pos[0];cache.center_z=pos[2];
            }
        }
        cache.seeded = true;
    }
    // 0.8.5：视角是跟着玩家（follow）还是被手指拖住看别处。
    let following = live && st.caches.get(&view_dim).is_some_and(|cache| cache.follow);
    // Only use the live dimension's player height; an offline tab retains
    // the last selected height even if another dimension is being explored.
    let cave={
        let cache=st.caches.get_mut(&view_dim).unwrap();
        cache.cave.observe(if live{local_y_for(host,&view_dim)}else{None});
        cache.cave
    };

    // Dirty metadata only if the saved view actually changes.
    let view={let c=&st.caches[&view_dim];(view_dim.clone(),c.center_x,c.center_z,c.scale,c.follow,c.cave)};
    if st.terrain.last_view.as_ref()!=Some(&view){
        st.terrain.last_view=Some(view);st.dirty=true;
    }
    // 格子粗细：一帧别超过 4.5 万个格子，小屏也至少 2 像素。
    let cell = ((rw * rh / MAX_CELLS).sqrt())
        .max(rh / 220.0)
        .max(2.0)
        .min(20.0)
        .ceil();
    let (scale, cx, cz) = {
        let cache = st.caches.get(&view_dim).unwrap();
        (cache.scale, cache.center_x, cache.center_z)
    };
    // 0.16.0：步长固定等于 scale×格子边长。原来 max(1.0) 会把放大到 1 格/像素以内的
    // 视野钉死在 1 格，地形不再跟着缩放走，和边框/玩家/标点的位置就对不上了。
    let step = scale * cell as f64;
    let cols = (rw / cell).ceil() as i32;
    let rows = (rh / cell).ceil() as i32;
    // 采样间距：一格盖几个方块。缓存按（间距, 层级, 层高）分层，平移/缩放都不用重采。
    // World map storage has exactly one genuine column per world block.
    // Zoom and dragging do not change the stored precision.
    let q = 1;
    let layer_key=cave.key(q);
    // The chosen zoom layer remains accurate even when acquisition is paused.
    st.caches.get_mut(&view_dim).unwrap().q=q;

    let ram_available=!export::active()&&cell_count(&st)<=MAX_RAM_CELLS&&dirty_pixels(&st.caches)<BACKPRESSURE_CELLS;
    let frame=st.frames;
    let dragging=st.drag.as_ref().is_some_and(|drag|drag.moved);
    // Always present the resident image first. Read only one historical tile
    // on occasional frames, and skip IO during a drag or an image build.
    let now=host.millis();
    let restored=if ram_available&&!dragging&&frame>0
        &&st.terrain.last_restore.is_none_or(|last|now.saturating_sub(last)>=MAP_RESTORE_MS)
        &&st.terrain.build.is_none()&&st.terrain.texture.build.as_ref().is_none_or(|b|b.chunks.is_empty())&&can_open_layer(st.caches.get(&view_dim).unwrap(),layer_key){
        st.terrain.last_restore=Some(now);
        let world_key=st.world_key.clone();
        restore_view(host,&world_key,&view_dim,st.caches.get_mut(&view_dim).unwrap(),layer_key,cx,cz,step,cols,rows,frame,1)
    }else{false};
    // Acquisition belongs to client_tick_pre, never ScreenRenderPost.
    let remaining=if access==ArchiveAccess::Ready&&live&&cfg.map&&cfg.record_new{
        st.caches.get(&view_dim).and_then(|c|c.levels.get(&layer_key)).and_then(|l|l.background.pending.front())
            .map_or(0,|(_,next)|256usize.saturating_sub(*next))
    }else{0};
    let total: usize = if remaining > 0 { 256 } else { 0 };

    // 2) 压暗整个屏幕：没采到的地方就是原 mod 那样"露出世界"。
    //    Y 层切片看的是地下，空洞不该透出地面，所以整屏压得几乎不透明。
    draw.fill([0.0, 0.0, screen[0], screen[1]], 0xFF000000);

    // 3) 地形：一份批次缓存着，视野没变、缓存没长就原样再交一次；
    //    重排时把同一行的同色格合并成一条，矩形数能少一大半。
    let color_mode = st.color_mode;
    let shape = [
        (step * 1000.0) as i64,
        cols as i64,
        rows as i64,
        cell as i64,
        rx as i64,
        ry as i64,
        rw as i64,
        rh as i64,
        q as i64,
        cave.mode as i64,
        layer_key.2 as i64,
        0, // Dragging translates the exact same precision batch.
        // 0.13.0：着色模式切换要重画地形。
        color_mode as i64,
    ];
    let key = [
        cx as i64,
        cz as i64,
        shape[0],
        shape[1],
        shape[2],
        shape[3],
        shape[4],
        shape[5],
        shape[6],
        shape[7],
        shape[8],
        shape[9],
        shape[10],
        shape[12],
    ];
    let texture_filled={
        let Maps{caches,terrain,world_key,..}=&mut *st;
        let level=caches.get(&view_dim).and_then(|c|c.levels.get(&layer_key));
        level.and_then(|level|{
            let scope=ImageScope{archive:world_key.clone(),dim:view_dim.clone(),layer:layer_key,color:color_mode,generation:level.generation};
            if !texture_stage(host,&mut terrain.texture,level,scope,area,[cx,cz],scale,dragging,restored){return None}
            terrain.build=None;terrain.batch.clear();terrain.shape=[i64::MIN;13];
            let tex=&mut terrain.texture;
            draw.push_clip(area);
            let mut result=0;
            if let Some(image)=tex.uploaded.as_ref(){
                let dst=image.frame.dst(area,[cx,cz],scale);
                // Render coarse resident columns only outside the buffered image.
                if !image.frame.covers(area,[cx,cz],scale){
                    result+=texture_preview(draw,level,color_mode,area,[cx,cz],scale,Some(dst));
                }
                if draw.sprite(MAP_TEXTURE_ID,[0.,0.,image.frame.size[0]as f32,image.frame.size[1]as f32],dst,None){
                    result+=image.filled;
                }else{
                    // An older host or resource reload rejected our texture.
                    tex.failed=true;tex.uploaded=None;tex.build=None;
                    draw.pop_clip();return None
                }
            }else{
                result+=texture_preview(draw,level,color_mode,area,[cx,cz],scale,None);
            }
            draw.pop_clip();Some(result)
        })
    };
    let filled = if let Some(n)=texture_filled{n}else {
        let Maps {caches,terrain,frames,..}=&mut *st;
        let level=caches.get(&view_dim).and_then(|c|c.levels.get(&layer_key));
        let count=level.map_or(0,|l|l.cells.len());
        let versions=level.map_or_else(Vec::new,|l|vec![(layer_key,l.generation,l.revision)]);
        let same_shape=terrain.dim==view_dim&&terrain.shape==shape;
        if !same_shape{
            // No wrong-dimension, wrong-layer or wrong-scale image.
            terrain.batch.clear();terrain.filled=0;
        }
        if terrain.build.as_ref().is_some_and(|b|b.dim!=view_dim||b.shape!=shape||
            b.versions.first().map(|v|v.1)!=versions.first().map(|v|v.1)||
            (b.center[0]-cx).abs()>rw as f64*scale*0.5||
            (b.center[1]-cz).abs()>rh as f64*scale*0.5){
            terrain.build=None;
        }
        let changed=!same_shape||terrain.key!=key||terrain.versions!=versions;
        if !restored&&terrain.build.is_none()&&changed&&
            (!same_shape||frames.wrapping_sub(terrain.built)>=TERRAIN_REFRESH){
            let mut chunks=level.map_or_else(Vec::new,|l|visible_recorded_chunks(l,area,[cx,cz],scale));
            // Prioritize the visible center. Only a small set of ready chunks
            // enters the staging buffer, never the entire resident column map.
            let center=((cx.floor()as i32).div_euclid(16),(cz.floor()as i32).div_euclid(16));
            chunks.sort_unstable_by_key(|&c|(region_distance(c,center),c));
            terrain.build=Some(TerrainBuild{chunks:chunks.into(),batch:Vec::new(),filled:0,
                dim:view_dim.clone(),key,shape,center:[cx,cz],cells:count,versions});
        }
        if !restored{
            if let Some(build)=terrain.build.as_mut(){
                let began=host.millis();
                for i in 0..MAP_BUILD_CHUNKS{
                    if i>0&&host.millis().saturating_sub(began)>=MAP_BUILD_MS{break}
                    let Some(chunk)=build.chunks.pop_front()else{break};
                    if let Some(level)=level{
                        if level.chunk_counts.contains_key(&chunk){
                            build.filled+=render_chunk(level,chunk,area,build.center,scale,color_mode,&mut build.batch);
                        }
                    }
                }
            }
            if terrain.build.as_ref().is_some_and(|b|b.chunks.is_empty()){
                let done=terrain.build.take().unwrap();
                terrain.batch=done.batch;terrain.filled=done.filled;
                terrain.dim=done.dim;terrain.key=done.key;terrain.shape=done.shape;
                terrain.orig=done.center;terrain.shift=[0,0];terrain.cells=done.cells;
                terrain.versions=done.versions;terrain.built=*frames;
            }
        }
        // Keep the last complete image while refreshing, or show the staged
        // image progressively on the initial open. Translate exact pixels.
        if terrain.dim==view_dim&&terrain.shape==shape{
            let [want_x,want_y]=terrain_translation([cx,cz],terrain.orig,scale);
            let (dx,dy)=(want_x.saturating_sub(terrain.shift[0]),want_y.saturating_sub(terrain.shift[1]));
            translate_batch(&mut terrain.batch,dx,dy);
            terrain.shift=[want_x,want_y];
        }
        if !terrain.batch.is_empty(){terrain.filled}
        else{terrain.build.as_ref().map_or(0,|b|b.filled)}
    };
    if texture_filled.is_none(){
    draw.push_clip(area);
    if !st.terrain.batch.is_empty(){
        let _=draw.gui_paint(&st.terrain.batch);
    }else if let Some(build)=st.terrain.build.as_mut(){
        let [dx,dy]=terrain_translation([cx,cz],build.center,scale);
        translate_batch(&mut build.batch,dx,dy);
        let _=draw.gui_paint(&build.batch);
        translate_batch(&mut build.batch,dx.saturating_neg(),dy.saturating_neg());
    }
    draw.pop_clip();
    }
    if st.grid {
        draw_chunk_grid(draw, area, cx, cz, scale);
    }
    // 0.13.0：史莱姆区块叠加层（仅主世界），需要当前存档能拿到世界种子（单机集成服务器）。
    if st.slime
        && view_dim == "minecraft:overworld"
        && let Some(seed) = host.level(&view_dim).and_then(|level| level.seed(host))
    {
        draw_slime_chunks(draw, area, cx, cz, scale, seed);
    }

    // 4) 0.8.6：红圈（实际渲染 LOD 边界）和它的说明文字都去掉了——
    //    看地图时它挡视线，也没人拿它做判断。LOD 数字不再计算（拖动时也不数了）。
    // 还在采样：报个进度，别让人以为卡住了。
    if !hidden && remaining > 0 && total > 0 {
        let done = total.saturating_sub(remaining);
        let percent = (done as f32 / total as f32 * 100.0).clamp(0.0, 100.0) as i32;
        let label = format!("地图加载中 {}%", percent);
        let lx = rx + 8.0;
        draw.fill([lx - 6.0, ry + 90.0, draw.text_width(&label) + 12.0, 16.0], 0xA0_00_00_00);
        draw.text(&label, [lx, ry + 94.0], 0xFF_FF_D24A, true);
    }

    if !hidden && access==ArchiveAccess::ReadOnly && st.save_error{
        // A genuine IO error is actionable; ordinary background saves do
        // not replace or overlay the map with a recovery warning.
        let label="档案保存暂缓，已保留已有地图";
        let x=(screen[0]-draw.text_width(label)-12.).max(2.);
        let y=(ry+rh-36.).max(2.);
        draw.fill([x-3.,y-2.,draw.text_width(label)+6.,14.],0xB0000000);
        draw.text(label,[x,y],GOLD,true);
    }
    if cfg.footsteps{
        crate::footsteps::draw(draw,&st.world_key,&view_dim,(layer_key.1,layer_key.2),t0,area,None,|p|[mx+((p[0]-cx)/scale)as f32,my+((p[2]-cz)/scale)as f32]);
    }
    if let Some(range)=st.chunk_selection.as_ref().filter(|r|r.current_for(&view_dim,&st.world_key)){
        if let Some([x,y,w,h])=chunk_range_rect(range,area,cx,cz,scale){
            draw.fill([x,y,w,h],0x6042A5F5);
            let line=1.0_f32.min(w).min(h);
            draw.fill([x,y,w,line],0xFF8DDBFF);
            draw.fill([x,y+h-line,w,line],0xFF8DDBFF);
            draw.fill([x,y,line,h],0xFF8DDBFF);
            draw.fill([x+w-line,y,line,h],0xFF8DDBFF);
        }
    }
    if !hidden && st.chunk_armed {
        let rect=chunk_arm_rect(screen);
        let _=draw.widget_button(rect,&Text::literal("拖动选区 · 点此取消"),true,false);
    }
    // 5) 八向方位标。
    if !hidden{draw_compass(draw, area);}

    // 6) 路点 + 生物点。
    let show_points = st.show_waypoints;
    let points = if cfg.waypoints && show_points {
        waypoints::enabled_in_dim(&view_dim)
    } else {
        Vec::new()
    };
    let selected = if hidden{None}else{st.selected.clone()};
    let mut marks: Vec<(String, [f32; 4])> = Vec::new();
    let mut bubbles: Vec<(String, [f32; 2], u32)> = Vec::new();
    for point in &points {
        let sx = mx + ((point.pos[0] - cx) / scale) as f32;
        let sy = my + ((point.pos[2] - cz) / scale) as f32;
        if sx < rx - 8.0 || sy < ry - 8.0 || sx > rx + rw + 8.0 || sy > ry + rh + 8.0 {
            continue;
        }
        let picked = selected.as_deref() == Some(point.name.as_str());
        // 0.16.0：世界地图上的标点光柱（渐隐竖条 + 底部光晕）按用户要求整段去掉，
        // 只保留 11px 的小图标和名字，不挡地图。
        // 0.15.0：图标缩小到 11px（选中 13px），未选中时在图标右边常显名字（Xaero 世界地图那样）。
        waypoint_badge(draw, sx, sy, point.color, point.icon, &point.name, picked);
        marks.push((point.name.clone(), [sx - 6.0, sy - 6.0, 12.0, 12.0]));
        if !picked {
            let label: String = if point.temporary{format!("临 · {}",point.name.chars().take(10).collect::<String>())}else{point.name.chars().take(12).collect()};
            let tw = draw.text_width(&label);
            let lx = if sx + 8.0 + tw <= rx + rw - 4.0 {
                sx + 8.0
            } else {
                (sx - 8.0 - tw).max(rx + 4.0)
            };
            draw.fill([lx - 2.0, sy - 6.0, tw + 4.0, 11.0], 0x66_00_00_00);
            draw.text(&label, [lx.round(), (sy - 4.0).round()], TEXT, true);
        }
        if picked {
            // 0.8.5：标点带上到玩家的水平距离，拖着地图看远处也知道「家还有多远」。
            let dx = point.pos[0] - cam[0];
            let dz = point.pos[2] - cam[2];
            let dist = (dx * dx + dz * dz).sqrt().round() as i64;
            bubbles.push((
                format!(
                    "{}  ({} {} {})  ·  {} 格",
                    point.name,
                    point.pos[0].floor() as i32,
                    point.pos[1].floor() as i32,
                    point.pos[2].floor() as i32,
                    dist
                ),
                [sx, sy],
                point.color,
            ));
        }
    }
    if cfg.mobs && live && st.marker_dim==view_dim && host.millis().saturating_sub(st.marker_at)<1500 {
        let mut heads=Vec::new();let mut occupied:Vec<[f32;2]>=Vec::new();
        let mut hovered: Option<(String, [f32; 2], u32)> = None;
        for marker in &st.markers {
            let sx = mx + ((marker.x - cx) / scale) as f32;
            let sy = my + ((marker.z - cz) / scale) as f32;
            if sx < rx || sy < ry || sx > rx + rw || sy > ry + rh {
                continue;
            }
            let dxm = mouse[0] - sx;
            let dym = mouse[1] - sy;
            if !hidden && hovered.is_none() && dxm * dxm + dym * dym <= 64.0 {
                hovered = Some((
                    format!(
                        "{}  X {} Z {}",
                        marker.label,
                        marker.x.floor() as i32,
                        marker.z.floor() as i32
                    ),
                    [sx, sy],
                    marker.color,
                ));
            }
            if let Some(icon)=marker.icon.as_ref()&&crate::radar::fits([sx,sy],area,false,5.)&&occupied.len()<48&&occupied.iter().all(|p|(p[0]-sx).abs()>8.||(p[1]-sy).abs()>8.){
                crate::radar::push_icon(&mut heads,icon,[sx,sy],8,marker.color);occupied.push([sx,sy]);continue
            }
            match marker.kind {
                1 => {
                    // 其他玩家：金色菱形 + 白边（0.15.0 从 6px 缩到 5px）。
                    draw.fill([sx - 2.5, sy - 2.5, 5.0, 5.0], marker.color);
                    draw.fill([sx - 0.5, sy - 2.5, 1.0, 5.0], 0xFF_FF_FF_FF);
                    draw.fill([sx - 2.5, sy - 0.5, 5.0, 1.0], 0xFF_FF_FF_FF);
                }
                4 => {
                    // 死亡点：粉色十字（0.15.0 从 6px 缩到 5px）。
                    draw.fill([sx - 2.5, sy - 0.5, 5.0, 1.0], marker.color);
                    draw.fill([sx - 0.5, sy - 2.5, 1.0, 5.0], marker.color);
                }
                3 => draw.fill([sx - 1.0, sy - 1.0, 2.0, 2.0], marker.color),
                2 => draw.fill([sx - 1.0, sy - 1.0, 2.0, 2.0], marker.color),
                _ => draw.fill([sx - 1.0, sy - 1.0, 2.0, 2.0], marker.color),
            }
        }
        if !heads.is_empty(){let _=draw.gui_paint(&heads);}
        if let Some(bubble_hit) = hovered {
            bubbles.push(bubble_hit);
        }
    }

    for (text, [sx, sy], color) in bubbles {
        bubble(draw, sx, sy, &text, color);
    }
    // Player coordinates must use the actual local player, the same source
    // as camera-follow. Draw an opaque, outlined marker even when the
    // platform does not expose the map sprite atlas.
    if live {
        let pos=host.local_player().and_then(|p|p.entity().position(host)).filter(|p|p.iter().all(|v|v.is_finite())).unwrap_or(camera.position);
        let px=mx+((pos[0]-cx)/scale)as f32;
        let py=my+((pos[2]-cz)/scale)as f32;
        if let Some((point,edge))=player_indicator(area,[px,py]){
            let dir=if edge{[px-mx,py-my]}else{player_direction(camera.yaw)};
            player_marker(draw,point[0],point[1],dir);
            if edge&&!hidden{
                let label="玩家";let width=draw.text_width(label);
                let tx=(point[0]-width/2.).clamp(rx+2.,(rx+rw-width-2.).max(rx+2.));
                let ty=if point[1]>my{point[1]-20.}else{point[1]+10.};
                draw.fill([tx-2.,ty-2.,width+4.,13.],0xD0101010);
                draw.text(label,[tx,ty],0xffffffff,true);
            }
        }
        if !hidden && !following && player_indicator(area,[px,py]).is_some_and(|(_,edge)|edge){
            let hint="视角已固定 · 按 P 回到你所在的位置";
            let width=draw.text_width(hint);
            draw.fill([mx-width*0.5-6.0,ry+rh-44.0,width+12.0,16.0],0xA0000000);
            draw.text(hint,[mx-width*0.5,ry+rh-40.0],GOLD,true);
        }
    }

    // 8) 选中的维度没有任何记录：直接说清楚（还在采样就先不说）。
    if !hidden && filled == 0 && remaining == 0 {
        let hint = if cave.mode == CAVE_FLOOR {
            format!("Y {} 附近暂无已记录的洞穴地面",cave.y)
        } else if cave.mode != 0 {
            format!("Y {} 当前范围暂无可见方块，部分区块可能未加载", cave.y)
        } else {
            format!(
                "{} 还没有地图记录——先在里面走动一次，再打开这张地图",
                dimension_name(&view_dim)
            )
        };
        let width = draw.text_width(&hint);
        draw.text(&hint, [(screen[0] - width) * 0.5, my], TEXT_DIM, true);
    }

    st.frames = st.frames.wrapping_add(1);
    let clock = st.frames;
    if hidden{
        drop(st);
        // Map data overlays stay; widget hit targets, status bar and popups do not.
        if GUI_HIDDEN.load(Ordering::Relaxed)==2{
            let _=draw.widget_button(reveal_rect(screen),&Text::literal("F1"),true,false);
        }
        return
    }
    let (tab_now, layer_mode, layer_y, layer_auto_now, grid_now, color_now, slime_now) = (
        st.tab,
        cave.mode,
        cave.y,
        cave.auto,
        st.grid,
        st.color_mode,
        st.slime,
    );
    let (tab_dims_now, tab_page_now) = (all_tab_dims(&st), st.tab_page);
    drop(st);

    // 9) 0.16.0：顶部维度页签保留在左上；原来右上角的全部功能按钮（关闭/标点/回中/
    //    缩小/放大/网格）搬到最左边第一排，洞穴/自动/模式/史莱姆在左边第二排，
    //    所有按钮统一 34×22 原版 widget_button，不再在右侧画任何按钮、也不再自绘按钮。
    let tab_total = tab_dims_now.len();
    let (tabs, tab_page) = tab_rects(screen, tab_total, tab_page_now);
    for (slot, rect) in tabs.iter().enumerate() {
        let index = tab_page + slot;
        let Some(dim) = tab_dims_now.get(index) else {
            continue;
        };
        let active = index == tab_now as usize;
        let title = tab_title(index, dim);
        let _ = draw.widget_button(*rect, &Text::literal(&title), true, active);
        if active {
            draw.fill([rect[0] + 3.0, rect[1] + rect[3] - 3.0, rect[2] - 6.0, 2.0], 0xFF_55_DD_55);
        }
    }
    if tab_total > 4 {
        let (left, right) = tab_arrow_rects(screen, tab_total);
        if let Some(left) = left {
            let _ = draw.widget_button(left, &Text::literal("<"), tab_page > 0, false);
        }
        if let Some(right) = right {
            let can_right = tab_page + 4 < tab_total;
            let _ = draw.widget_button(right, &Text::literal(">"), can_right, false);
        }
    }
    let side = side_rects(screen);
    let _ = draw.widget_button(side[0], &Text::literal("x"), true, false);
    let _ = draw.widget_button(side[1], &Text::literal("W"), true, false);
    let _ = draw.widget_button(side[2], &Text::literal("P"), true, false);
    let zoom = zoom_rects(screen);
    let _ = draw.widget_button(zoom[0], &Text::literal("-"), true, false);
    let _ = draw.widget_button(zoom[1], &Text::literal("+"), true, false);
    let gr = grid_rect(screen);
    let _ = draw.widget_button(gr, &Text::literal("网格"), true, grid_now);
    if grid_now {
        draw.fill([gr[0] + 2.0, gr[1] + gr[3] - 3.0, gr[2] - 4.0, 2.0], 0xFF_55_DD_55);
    }
    // 地表 → 洞穴地面 → 原精确切片 → 地表；按钮显示下一个模式。
    let cave_label = match layer_mode{0=>"洞穴",CAVE_FLOOR=>"切片",_=>"地表"};
    let _ = draw.widget_button(layer_toggle_rect(), &Text::literal(cave_label), true, layer_mode != 0);
    let cave_on = layer_mode != 0;
    let _ = draw.widget_button(layer_minus_rect(), &Text::literal("-"), cave_on, false);
    let _ = draw.widget_button(layer_plus_rect(), &Text::literal("+"), cave_on, false);
    let auto_rect = auto_layer_rect();
    let _ = draw.widget_button(auto_rect, &Text::literal("自动"), cave_on, cave_on && layer_auto_now);
    if cave_on && layer_auto_now {
        draw.fill(
            [auto_rect[0] + 2.0, auto_rect[1] + auto_rect[3] - 3.0, auto_rect[2] - 4.0, 2.0],
            0xFF_55_DD_55,
        );
    }
    if cave_on {
        let y_text = if layer_auto_now {
            format!("{} · {}Y {}",if layer_mode==CAVE_FLOOR{"洞穴"}else{"切片"},if live{"自动"}else{"上次"}, layer_y)
        } else {
            format!("{} · Y {}",if layer_mode==CAVE_FLOOR{"洞穴"}else{"切片"}, layer_y)
        };
        draw.text(&y_text, [242.0, 66.0], TEXT, true);
    }
    let mode_label = COLOR_MODES[color_now as usize];
    let _ = draw.widget_button(color_mode_rect(), &Text::literal(mode_label), true, color_now != 0);
    let _ = draw.widget_button(slime_rect(), &Text::literal("史莱姆"), true, slime_now);
    let _=draw.widget_button(tool_rect(12),&Text::literal("地图"),true,crate::profiles::is_open());
    let _=draw.widget_button(tool_rect(13),&Text::literal("足迹"),true,cfg.footsteps);
    let exporting=export::active();
    let _=draw.widget_button(tool_rect(14),&Text::literal(if exporting{"取消"}else{"导出"}),true,exporting);
    let _=draw.widget_button(tool_rect(15),&Text::literal("坐标"),true,false);
    let show_points=lock(&STATE).show_waypoints;
    let _=draw.widget_button(tool_rect(16),&Text::literal("标点"),true,show_points);
    let _=draw.widget_button(tool_rect(17),&Text::literal("跟随"),live,following);
    let _=draw.widget_button(tool_rect(18),&Text::literal("F1"),true,false);
    let _=draw.widget_button(tool_rect(19),&Text::literal("生物"),true,false);
    // Offline dimension tabs are historical views of the currently selected
    // archive, not permission to record to a different dimension's archive.
    if let Some(name)=crate::profiles::display_name(host){
        let prefix=if live{"记录档案: "}else{"浏览档案: "};
        let mut title=format!("{prefix}{name}");
        let max=(screen[0]-16.).max(0.);
        while !title.is_empty()&&draw.text_width(&title)>max{title.pop();}
        if title.len()>prefix.len(){let w=draw.text_width(&title);draw.text(&title,[(screen[0]-w-8.).max(8.),(bar_rect(screen)[1]-32.).max(110.)],GOLD,true);}
    }
    if slime_now {
        let rect = slime_rect();
        draw.fill([rect[0] + 2.0, rect[1] + rect[3] - 3.0, rect[2] - 4.0, 2.0], 0xFF_55_DD_55);
    }

    // 9b) 光标世界坐标 / 区块 / 当前比例（Xaero 世界地图那样的悬停提示）。
    if hit(area, mouse) {
        let wx = cx + (mouse[0] - mx) as f64 * scale;
        let wz = cz + (mouse[1] - my) as f64 * scale;
        let bx = wx.floor() as i32;
        let bz = wz.floor() as i32;
        let text = format!(
            "X {} Z {} · 区块 {} {} · {:.2} 格/像素",
            bx,
            bz,
            bx >> 4,
            bz >> 4,
            scale
        );
        let width = draw.text_width(&text) + 12.0;
        let hx = (mouse[0] + 12.0).min(screen[0] - width - 6.0).max(6.0);
        let hy = (mouse[1] + 14.0).min(bar_rect(screen)[1] - 22.0).max(30.0);
        draw.fill([hx, hy, width, 18.0], 0xD8_0A_0F_14);
        draw.fill([hx, hy, width, 1.0], PANEL_LINE);
        draw.text(&text, [hx + 6.0, hy + 5.0], TEXT, true);
    }

    // 10) 底部信息条：两边维度的坐标 + 生物群系。
    let (bar_pos,y_known)=if live{
        (host.local_player().and_then(|p|p.entity().position(host)).unwrap_or(camera.position),true)
    }else{([cx,f64::from(cave.y),cz],cave.mode!=0)};
    draw_bar(draw,host,screen,bar_pos,&view_dim,y_known);

    // 11) 0.16.0：原右上角按钮已全部移到左侧工具栏，这里不再重复绘制。

    // 12) 路点列表（默认收起，W 或按钮打开）。
    let rows = if lock(&STATE).list_open {
        draw_panel(draw,host,screen,&waypoints::in_dim(""),selected.as_deref(),camera.position,&camera.dimension,mouse)
    } else {
        lock(&PANEL_TOGGLE).clear();
        Vec::new()
    };
    *lock(&PANEL_ROWS) = rows;
    *lock(&MARKS) = marks;

    // 13) 右键菜单 / 区块信息 / 提示条 / 命名对话框，一层盖一层。
    draw_menu(draw, screen);
    draw_info(draw, screen);
    draw_notice(draw, screen, clock);
    draw_dialog(draw, host, screen, mouse);
    draw_jump(draw,host,screen,mouse);
    crate::profiles::draw(host,draw,screen,mouse);crate::radar::draw_menu(host,draw,screen);

    // 14) 自检行（0.6.4）。闪退时没有任何日志，只能靠这一行看"死之前"的规模：
    //     格 = 三个维度所有缓存层加起来多少格，面 = 这一帧交给 gui_paint 多少个方块，
    //     ms = 这一帧一共花了多少毫秒（引擎给的上限是 100）。
    let (cells, quads) = {
        let st = lock(&STATE);
        let cells: usize = st
            .caches
            .values()
            .flat_map(|cache| cache.levels.values())
            .map(|level| level.cells.len())
            .sum();
        (cells, st.terrain.batch.len())
    };
    let ms = host.millis().saturating_sub(t0);
    let (pending,failed)={let st=lock(&STATE);(dirty_pixels(&st.caches),st.save_error)};
    let line = if pending>=BACKPRESSURE_CELLS||failed{format!("地图保存待处理 {} 格 · 保护旧档",pending)}else{format!("格 {} · 面 {} · {} ms", cells, quads, ms)};
    let [_, _, _, mh] = area;
    draw.fill([rx + 4.0, ry + mh - 18.0, draw.text_width(&line) + 10.0, 14.0], 0x90_00_00_00);
    draw.text(&line, [rx + 8.0, ry + mh - 16.0], 0xFF9A_A4_AE, false);
}

/// 采队首那一批网格点。返回（队里还剩多少，队列总长），给右上角的进度用。
///
/// 队列只在视野挪了 1/4 屏、尺寸变了、或者队空了而视野又动过的时候才重排
/// （`rebuild_pending`，按圈往外生成、不排序）。站着不动打开地图时排一次就够，
/// 拖动时一屏也只重排四次——0.4.0 每帧都重排 + 排序，是超 100ms 被杀的主因。
#[allow(clippy::too_many_arguments)]
fn scan(
    cache: &mut DimCache,
    host: &dyn ClientHost,
    world: &LevelRef,
    key: LevelKey,
    cam_x: f64,
    cam_y: f64,
    cam_z: f64,
    cave: bool,
    cx: f64,
    cz: f64,
    step: f64,
    cols: i32,
    rows: i32,
    frame: u64,
    dragging: bool,
) -> (usize, usize) {
    let q = key.0;
    if !can_open_layer(cache,key){return (0,0)}
    if cache.levels.get(&key).is_some_and(|l|l.cells.len()>MAX_CELLS_PER_LEVEL){
        let l=cache.levels.get_mut(&key).unwrap();trim_tiles(l,grid(cx,q),grid(cz,q));
        if l.cells.len()>MAX_CELLS_PER_LEVEL{return(l.remaining(),l.pending.len())}
    }
    cache.q = q;
    // The foreground can clear/rebuild missing samples. Reconcile the
    // independent background cursor on the first tick after closing it.
    cache.level_mut(key,frame).background=BackgroundQueue::default();
    // 0.8.4：手指正在拖地图时，不重排队列、也不采样。
    // 拖动中视野中心每帧都在动，重排一次就是按圈生成十几万格、再查一遍哈希表，
    // 和地形重建叠在同一帧就是 0.8.3 那次崩溃（日志 14:25:10）。松手后第一帧再补。
    if dragging {
        let level = cache.level_mut(key, frame);
        return (level.remaining(), level.pending.len());
    }
    // 下界：洞穴带取玩家脚上皮那一层；其它维度照旧按地表。
    let band = if cave {
        Some(cam_y.floor() as i32)
    } else {
        None
    };
    // Use the actual client chunk journal. Unloaded terrain is never treated
    // as newly explored, and newly received chunks immediately become eligible.
    let now=host.millis();
    cache.roster.update(host,world,now);
    let radius=render_chunk_radius(host.graphics_options().render_distance);
    let player_chunk=((cam_x.floor()as i32).div_euclid(16),(cam_z.floor()as i32).div_euclid(16));
    let scope=(player_chunk.0,player_chunk.1,radius);
    let roster=allowed_chunks(cache.roster.loaded.as_deref(),player_chunk,radius);
    let roster_rev=cache.roster.revision;
    // 1) 必要时重排队列。
    // 洞穴带挪了高度：旧的"探空"结论作废（`shift_band` 顺手把探空的格子删掉）。
    let reband = match band {
        Some(b) => cache.level_mut(key, frame).shift_band(b),
        None => false,
    };
    let rebuilt = {
        let level = cache.level_mut(key, frame);
        let need_w = cols as f64 * step;
        let need_h = rows as f64 * step;
        let built_w = level.built_cols.max(0) as f64 * level.built_step;
        let built_h = level.built_rows.max(0) as f64 * level.built_step;
        let far = (cx - level.built_cx).abs() > need_w * 0.25
            || (cz - level.built_cz).abs() > need_h * 0.25;
        // 尺寸变了、采样间距变了、或者视野面积明显变大/变小（缩放）才重排。
        let resized = level.built_cols != cols
            || level.built_rows != rows
            || level.built_q != q
            || need_w > built_w * 1.25
            || need_h > built_h * 1.25
            || built_w > need_w * 1.6
            || built_h > need_h * 1.6;
        let touched = far
            || resized
            || (cx - level.built_cx).abs() > 1.0
            || (cz - level.built_cz).abs() > 1.0;
        // 0.8.2：手指拖地图时 `far` 几乎每帧都成立，而重排一次要按圈生成十几万个格子。
        // 拖动中只允许每 4 帧重排一次（缩放、换层这类 resized/reband 不受限），
        // 否则一秒钟会重排六十次，直接把 100 ms 的钩子预算撞穿（0.8.1 就是这样崩的）。
        let roster_changed=level.built_roster!=roster_rev||level.built_limit!=Some(scope);
        let journal_repack=roster_changed&&(level.remaining()==0||now.saturating_sub(level.built_ms)>=250);
        let forced = resized || reband || journal_repack;
        let relaxed = far || (touched && level.remaining() == 0);
        let too_soon = dragging && frame.wrapping_sub(level.repack) < 4;
        if forced || (relaxed && !too_soon) {
            if roster_changed{level.clear_missing();if level.built_limit!=Some(scope){level.cave_repair_cursor=0;}}
            rebuild_pending(level, q, cam_x, cam_z, cx, cz, step, cols, rows, frame,Some(&roster));
            level.built_roster=roster_rev;level.built_limit=Some(scope);
            level.built_ms=now;
            true
        } else {
            false
        }
    };
    // 2) Retry unloaded cells fairly; failures return to the tail.
    if frame % RETRY_EVERY == 0 {
        if let Some(level)=cache.levels.get_mut(&key) {
            let mut retry=level.take_missing(if key.1==CAVE_FLOOR{CAVE_FLOOR_SCAN}else{RETRY_PER_ROUND});
            retry.retain(|&k|sample_loaded(k,q,&roster));
            if !retry.is_empty(){probe_host(level,host,world,key,&retry,band);}
        }
    }
    // 3) Only genuine samples of this resolution enter its archive.
    // Other resolutions are a display fallback, never a new observation.
    let budget=if key.1==CAVE_FLOOR{CAVE_FLOOR_FRAME}else if cave{CAVE_SCAN_PER_FRAME}else if rebuilt{SCAN_ON_REBUILD}else{SCAN_PER_FRAME};
    let (ask,offsets,processed)=cache.levels.get_mut(&key).map_or_else(
        ||(Vec::new(),Vec::new(),0),|level|plan_acquisition_live(level,budget,q,Some(&roster)));
    // 3b) 问宿主：分成小批，批与批之间看一次时钟（0.6.1）。
    //     0.6.0 是一次性把 448 列全交给 `client_surface_heights`，再逐列探三格，
    //     大范围加载时一帧就过 100ms（日志第 227 行）。现在每批 16 列、累计 8ms 就停手，
    //     没轮到的列不消耗游标，下一帧从原处接着来。
    let mut asked = 0usize;
    if !ask.is_empty() {
        let start = host.millis();
        if let Some(level) = cache.levels.get_mut(&key) {
            while asked < ask.len() {
                if asked > 0 && host.millis().saturating_sub(start) >= if key.1==CAVE_FLOOR{CAVE_FLOOR_MS}else if cave{CAVE_SCAN_MS}else{SCAN_MS} {
                    break;
                }
                let end = (asked + if key.1==CAVE_FLOOR{CAVE_FLOOR_SCAN}else if cave{16}else{SCAN_CHUNK}).min(ask.len());
                probe_host(level, host, world, key, &ask[asked..end], band);
                asked = end;
            }
        }
    }
    // Time-limited native calls can stop halfway through a sparse batch.
    // Advance only to the first unasked cell, even if already-known cells
    // were interleaved with the pending requests.
    let processed=acquisition_advance(&offsets,processed,asked);
    let Some(level)=cache.levels.get_mut(&key)else{return(0,0)};
    level.cursor=level.cursor.saturating_add(processed).min(level.pending.len());
    // Revisit old cave observations in the live player chunk after the
    // acquisition pass, without deleting or relabelling any archived region.
    if key.1==CAVE_FLOOR&&frame%4==0&&host.hook_budget_remaining().is_none_or(|ms|ms>=20)
        &&roster.contains(&player_chunk){
        let repair=cave_repair_batch(level,player_chunk);
        if !repair.is_empty(){probe_cave_floor(level,host,world,key,&repair);}
    }
    if level.cells.len() > MAX_CELLS_PER_LEVEL {
        trim_tiles(level,grid(cx,q),grid(cz,q));
    }
    (level.remaining(), level.pending.len())
}

#[cfg(test)]
fn plan_acquisition(level:&mut Level,budget:usize)->(Vec<(i32,i32)>,Vec<usize>,usize){
    plan_acquisition_live(level,budget,1,None)
}
fn render_chunk_radius(distance:i32)->i32{distance.clamp(1,MAX_LIVE_CHUNK_RADIUS)}
fn allowed_chunks(resident:Option<&HashSet<(i32,i32)>>,center:(i32,i32),radius:i32)->HashSet<(i32,i32)>{
    let radius=render_chunk_radius(radius);
    let mut allowed=HashSet::with_capacity(((radius*2+1)*(radius*2+1))as usize);
    for dz in -radius..=radius{for dx in -radius..=radius{
        let (Some(x),Some(z))=(center.0.checked_add(dx),center.1.checked_add(dz))else{continue};
        if resident.is_none_or(|r|r.contains(&(x,z))){allowed.insert((x,z));}
    }}
    allowed
}
#[test]fn render_distance_caps_actual_new_chunks_and_black_unknown(){
    assert_eq!([render_chunk_radius(2),render_chunk_radius(8),render_chunk_radius(32)],[2,4,4]);
    let resident=HashSet::from([(-10,3),(-2,3),(-1,3),(7,3)]);
    assert_eq!(allowed_chunks(Some(&resident),(-2,3),2),HashSet::from([(-2,3),(-1,3)]));
    assert_eq!(allowed_chunks(Some(&resident),(-2,3),32),HashSet::from([(-2,3),(-1,3)]));
    assert_eq!(allowed_chunks(None,(-2,3),8).len(),81);
    assert!(display_sample(None,(7,3)).is_none());
}
fn sample_loaded(k:(i32,i32),q:i32,loaded:&HashSet<(i32,i32)>)->bool{
    let x=i64::from(k.0)*i64::from(q);let z=i64::from(k.1)*i64::from(q);
    loaded.contains(&((x.div_euclid(16))as i32,(z.div_euclid(16))as i32))
}
fn plan_acquisition_live(level:&mut Level,budget:usize,q:i32,loaded:Option<&HashSet<(i32,i32)>>)->(Vec<(i32,i32)>,Vec<usize>,usize){
    let start=level.cursor.min(level.pending.len());
    let end=start.saturating_add(PENDING_PER_FRAME).min(level.pending.len());
    let mut ask=Vec::with_capacity(budget);
    let mut offsets=Vec::with_capacity(budget);
    let mut processed=0;
    for (i,&k) in level.pending[start..end].iter().enumerate(){
        if recorded_sample(level,k)||loaded.is_some_and(|r|!sample_loaded(k,q,r)){processed=i+1;continue}
        // A missing resident pixel is not a new world pixel until the
        // corresponding persistent region was successfully checked.
        let tile=tile_of(k);
        if !level.disk_seen.contains(&tile){
            level.disk_waiting.insert(tile);processed=i+1;continue;
        }
        if ask.len()>=budget{break}
        ask.push(k);offsets.push(i);processed=i+1;
    }
    (ask,offsets,processed)
}
fn cave_repair_batch(level:&mut Level,chunk:(i32,i32))->Vec<(i32,i32)>{
    let mut out=Vec::new();
    for _ in 0..CAVE_REPAIR_SCAN{
        let i=level.cave_repair_cursor%256;level.cave_repair_cursor=(i+1)%256;
        let p=(chunk.0*16+(i%16)as i32,chunk.1*16+(i/16)as i32);
        if recorded_sample(level,p)&&level.disk_seen.contains(&tile_of(p)){out.push(p);}
    }
    out
}
#[test]fn cave_repair_revisits_only_known_disk_checked_cells_in_player_chunk(){
    let mut l=Level::new();let chunk=(-1,2);let start=(-16,32);
    l.cells.insert(start,Cell::empty_at(20));
    l.cells.insert((-15,32),Cell{color:0x123456,..Cell::default()});
    l.cells.insert((0,32),Cell::empty_at(20));
    assert!(cave_repair_batch(&mut l,chunk).is_empty());
    l.cave_repair_cursor=0;l.disk_seen.insert(tile_of(start));
    assert_eq!(cave_repair_batch(&mut l,chunk),vec![start,(-15,32)]);
    assert_eq!(l.cave_repair_cursor,CAVE_REPAIR_SCAN);
    assert!(l.cells.contains_key(&(0,32)));assert_eq!(l.cells.len(),3);
}
fn acquisition_advance(offsets:&[usize],processed:usize,asked:usize)->usize{
    offsets.get(asked).copied().unwrap_or(processed)
}

#[test]fn cross_resolution_fallback_is_not_a_recorded_observation_and_budget_does_not_skip(){
    let mut coarse=Level::new();
    let coarse_key=(16,0,0);let fine_key=(1,0,0);
    insert_cell(&mut coarse,coarse_key,(0,0),Cell{color:0xff992211,..Cell::default()});
    let mut fine=Level::new();fine.disk_seen.insert((0,0));
    fine.pending=vec![(1,0),(2,0),(3,0),(4,0),(5,0),(6,0)];
    insert_cell_inner(&mut fine,fine_key,(3,0),Cell{color:0xff112299,..Cell::default()},false);
    insert_cell_inner(&mut fine,fine_key,(5,0),Cell{color:0xff112299,..Cell::default()},false);
    assert!(display_sample(None,(1,0)).is_none());
    let(ask,offsets,processed)=plan_acquisition(&mut fine,3);
    assert_eq!(ask,vec![(1,0),(2,0),(4,0)]);
    assert_eq!(offsets,vec![0,1,3]);
    assert_eq!(processed,5);
    assert_eq!(acquisition_advance(&offsets,processed,0),0);
    assert_eq!(acquisition_advance(&offsets,processed,1),1);
    assert_eq!(acquisition_advance(&offsets,processed,2),3);
    assert_eq!(acquisition_advance(&offsets,processed,3),5);
    assert!(fine.dirty_cells.is_empty()&&!fine.cells.contains_key(&(1,0)));
    fine.cursor=acquisition_advance(&offsets,processed,1);
    assert_eq!(plan_acquisition(&mut fine,3).0,vec![(2,0),(4,0),(6,0)]);
}

/// 按当前视野重排队列：从玩家脚下那一格开始，一圈一圈往外生成，缺的才入队。
///
/// 不排序、不算距离，生成量就是视野面积，所以拖动时重排四次也花不了多少时间。
#[allow(clippy::too_many_arguments)]
fn rebuild_pending(
    level: &mut Level,
    q: i32,
    cam_x: f64,
    cam_z: f64,
    cx: f64,
    cz: f64,
    step: f64,
    cols: i32,
    rows: i32,
    frame: u64,
    loaded:Option<&HashSet<(i32,i32)>>,
) {
    // 玩家走远了：原先"没加载"的那些列可能已经加载了，全部重新排队。
    if (cam_x - level.missing_at[0]).abs() + (cam_z - level.missing_at[1]).abs() > 24.0 {
        level.clear_missing();
        level.missing_at = [cam_x, cam_z];
    }
    let half_w = cols as f64 * step * 0.5;
    let half_h = rows as f64 * step * 0.5;
    let mut gx_min = grid(cx - half_w, q);
    let mut gx_max = grid(cx + half_w, q);
    let mut gz_min = grid(cz - half_h, q);
    let mut gz_max = grid(cz + half_h, q);
    // Fully sample chunks intersecting the visible view, never just their
    // visible sliver. Residency and the render-distance cap still apply.
    if q==1 {
        (gx_min,gx_max)=chunk_aligned(gx_min,gx_max);
        (gz_min,gz_max)=chunk_aligned(gz_min,gz_max);
    }
    // 玩家那一格夹回视野里：不然去很远的地图上会生成上百万个圈。
    let pgx = grid(cam_x, q).clamp(gx_min, gx_max);
    let pgz = grid(cam_z, q).clamp(gz_min, gz_max);
    let max_r = (gx_max - pgx)
        .max(pgx - gx_min)
        .max((gz_max - pgz).max(pgz - gz_min));
    let mut need: Vec<(i32, i32)> = std::mem::take(&mut level.pending);
    need.clear();
    let capacity=(i64::from(gx_max)-i64::from(gx_min)+1).saturating_mul(i64::from(gz_max)-i64::from(gz_min)+1).clamp(0,MAX_CELLS_PER_LEVEL as i64)as usize;
    let capacity=loaded.map_or(capacity,|r|capacity.min(r.len().saturating_mul(256)));
    if need.capacity()<capacity {need.reserve(capacity);}
    if let Some(loaded)=loaded{
        queue_loaded_chunks(level,loaded,q,(gx_min,gx_max,gz_min,gz_max),(pgx,pgz),&mut need);
    }else{
    queue_push(level, gx_min, gx_max, gz_min, gz_max, pgx, pgz, &mut need);
    for r in 1..=max_r {
        for gx in (pgx - r)..=(pgx + r) {
            queue_push(level, gx_min, gx_max, gz_min, gz_max, gx, pgz - r, &mut need);
            queue_push(level, gx_min, gx_max, gz_min, gz_max, gx, pgz + r, &mut need);
        }
        for gz in (pgz - r + 1)..=(pgz + r - 1) {
            queue_push(level, gx_min, gx_max, gz_min, gz_max, pgx - r, gz, &mut need);
            queue_push(level, gx_min, gx_max, gz_min, gz_max, pgx + r, gz, &mut need);
        }
    }
    }
    level.pending = need;
    level.cursor = 0;
    level.built_cx = cx;
    level.built_cz = cz;
    level.built_cols = cols;
    level.built_rows = rows;
    level.built_step = step;
    level.built_q = q;
    level.repack = frame;
}

// Sample only integer grid points whose actual world block lies in a loaded
// chunk. This works for negative coordinates and non-power-of-two quanta.
fn queue_loaded_chunks(level:&Level,loaded:&HashSet<(i32,i32)>,q:i32,bounds:(i32,i32,i32,i32),player:(i32,i32),need:&mut Vec<(i32,i32)>){
    let (xmin,xmax,zmin,zmax)=bounds;let q=i64::from(q.max(1));
    let ceil_grid=|x:i64|x.div_euclid(q)+i64::from(x.rem_euclid(q)!=0);
    let mut regions=Vec::new();
    for &(cx,cz) in loaded{
        let x=i64::from(cx)*16;let z=i64::from(cz)*16;
        let a=ceil_grid(x).max(i64::from(xmin));let b=(x+15).div_euclid(q).min(i64::from(xmax));
        let c=ceil_grid(z).max(i64::from(zmin));let d=(z+15).div_euclid(q).min(i64::from(zmax));
        if a>b||c>d{continue}
        let dx=i64::from(player.0).clamp(a,b)-i64::from(player.0);
        let dz=i64::from(player.1).clamp(c,d)-i64::from(player.1);
        regions.push((dx*dx+dz*dz,a as i32,b as i32,c as i32,d as i32));
    }
    regions.sort_unstable();
    for (_,a,b,c,d) in regions{
        for z in c..=d{for x in a..=b{queue_push(level,xmin,xmax,zmin,zmax,x,z,need);}}
    }
}

#[test]fn actual_loaded_chunks_queue_signed_exact_grid_only(){
    let mut l=Level::new();
    let loaded=HashSet::from([(-1,-1),(0,0),(3,0)]);
    let q=3;let bounds=(-10,20,-10,10);let mut need=Vec::new();
    l.cells.insert((0,0),Cell{color:3,..Cell::default()});
    queue_loaded_chunks(&l,&loaded,q,bounds,(0,0),&mut need);
    let expected:HashSet<_>=(-10..=20).flat_map(|x|(-10..=10).map(move |z|(x,z))).filter(|&k|k!=(0,0)&&sample_loaded(k,q,&loaded)).collect();
    assert_eq!(need.iter().copied().collect::<HashSet<_>>(),expected);
    assert_eq!(need.len(),expected.len());
    assert!(need.iter().all(|&k|sample_loaded(k,q,&loaded)));
    assert!(need[..35.min(need.len())].iter().all(|&(x,_)|x<16));
    l.pending=vec![(0,1),(10,1),(16,1)];
    for k in l.pending.clone(){l.disk_seen.insert(tile_of(k));}
    assert_eq!(plan_acquisition_live(&mut l,32,q,Some(&loaded)).0,vec![(0,1),(16,1)]);
}

/// 视野内、还没采、也没问过"没加载"的网格点才入队。
#[allow(clippy::too_many_arguments)]
fn queue_push(
    level: &Level,
    gx_min: i32,
    gx_max: i32,
    gz_min: i32,
    gz_max: i32,
    gx: i32,
    gz: i32,
    need: &mut Vec<(i32, i32)>,
) {
    if gx < gx_min || gx > gx_max || gz < gz_min || gz > gz_max {
        return;
    }
    let key = (gx, gz);
    if !recorded_sample(level,key) && !level.missing.contains(&key) {
        need.push(key);
    }
}

/// 别的采样间距里有没有现成的这一格（缩小时从细的那层推，放大时从粗的那层凑）。
///
/// `others` 是同一层高下别的采样间距，由细到粗排好；细层最准，所以取第一个有色的。
fn chunk_aligned(min:i32,max:i32)->(i32,i32){
    (min.div_euclid(16).saturating_mul(16),max.div_euclid(16).saturating_mul(16).saturating_add(15))
}
fn complete_chunk(level:&Level,c:(i32,i32))->bool{
    level.chunk_counts.get(&c)==Some(&256)
}
fn display_sample(level:Option<&Level>,key:(i32,i32))->Option<Cell>{
    let level=level?;
    level.cells.get(&key).filter(|c|c.recorded()).copied()
}
// The sampling/painting stride is a pure function of stable view size and
// zoom, not dragging, position, archive coverage or which chunk was loaded.
// Paint genuine recorded pixels, even before all 256 columns are acquired.
fn render_stride(_area:[f32;4],scale:f64)->i32{
    // Never merge several blocks while the map is at one block per
    // display pixel or closer. Coarser views only sample pixels that
    // would otherwise collapse to subpixel geometry.
    let n=scale.floor().clamp(1.,16.)as u32;
    (1u32 << (31-n.leading_zeros())) as i32
}
fn visible_recorded_chunks(level:&Level,area:[f32;4],center:[f64;2],scale:f64)->Vec<(i32,i32)>{
    let hx=area[2]as f64*scale*0.5;let hz=area[3]as f64*scale*0.5;
    let xmin=((center[0]-hx).floor()as i32).div_euclid(16);
    let xmax=((center[0]+hx).ceil()as i32).div_euclid(16);
    let zmin=((center[1]-hz).floor()as i32).div_euclid(16);
    let zmax=((center[1]+hz).ceil()as i32).div_euclid(16);
    // Iterate the compact resident chunk index instead of visiting up to
    // 180k column hashes every time the map image is rebuilt.
    let mut ready:Vec<_>=level.chunk_counts.iter().filter_map(|(&(x,z),&n)|
        (n>0&&x>=xmin&&x<=xmax&&z>=zmin&&z<=zmax).then_some((x,z))).collect();
    ready.sort_unstable_by_key(|&(x,z)|(z,x));
    ready
}
fn translate_batch(batch:&mut [GuiDraw],dx:i32,dy:i32){
    if dx==0&&dy==0{return}
    for item in batch{
        if let GuiDraw::Fill{x0,y0,x1,y1,..}=item{
            *x0=x0.saturating_add(dx);*x1=x1.saturating_add(dx);
            *y0=y0.saturating_add(dy);*y1=y1.saturating_add(dy);
        }
    }
}
fn push_terrain_run(out:&mut Vec<GuiDraw>,prior:&[(i32,i32,u32,usize)],row:&mut Vec<(i32,i32,u32,usize)>,
    x0:i32,y0:i32,x1:i32,y1:i32,color:u32){
    if x0>=x1||y0>=y1{return}
    if let Some(&(_,_,_,i))=prior.iter().find(|&&(a,b,c,_)|a==x0&&b==x1&&c==color){
        if let GuiDraw::Fill{y1:end,..}=&mut out[i]{
            if *end==y0{*end=y1;row.push((x0,x1,color,i));return}
        }
    }
    let i=out.len();out.push(GuiDraw::Fill{x0,y0,x1,y1,color});row.push((x0,x1,color,i));
}
fn render_chunk(level:&Level,chunk:(i32,i32),area:[f32;4],center:[f64;2],scale:f64,mode:u8,out:&mut Vec<GuiDraw>)->usize{
    let stride=render_stride(area,scale);let [rx,ry,rw,rh]=area;
    let sx=|x:i32|((rx+rw*0.5)as f64+(x as f64-center[0])/scale).round().clamp(rx as f64,(rx+rw)as f64)as i32;
    let sy=|z:i32|((ry+rh*0.5)as f64+(z as f64-center[1])/scale).round().clamp(ry as f64,(ry+rh)as f64)as i32;
    let (x,z)=(chunk.0*16,chunk.1*16);
    let mut filled=0;
    let mut prior=Vec::with_capacity(16);let mut row=Vec::with_capacity(16);
    for dz in (0..16).step_by(stride as usize){
        let y0=sy(z+dz);let y1=sy(z+dz+stride);
        if y0>=y1{continue}
        row.clear();
        let mut run:Option<(i32,u32)>=None;
        for dx in (0..16).step_by(stride as usize){
            let color=level.cells.get(&(x+dx+stride/2,z+dz+stride/2)).filter(|c|c.recorded()).map_or(0,|c|mode_cell_color(c,mode));
            if color!=0{filled+=1;}
            if run.is_some_and(|(_,c)|c==color&&color!=0){continue}
            if let Some((start,prev))=run{push_terrain_run(out,&prior,&mut row,sx(x+start),y0,sx(x+dx),y1,prev);}
            run=(color!=0).then_some((dx,color));
        }
        if let Some((start,color))=run{push_terrain_run(out,&prior,&mut row,sx(x+start),y0,sx(x+16),y1,color);}
        std::mem::swap(&mut prior,&mut row);
    }
    filled
}
#[cfg(test)]
fn render_recorded_chunks(level:&Level,area:[f32;4],center:[f64;2],scale:f64,mode:u8,out:&mut Vec<GuiDraw>)->usize{
    visible_recorded_chunks(level,area,center,scale).into_iter().map(|c|render_chunk(level,c,area,center,scale,mode,out)).sum()
}
#[test]fn indexed_complete_chunk_and_vertical_merge_preserve_exact_pixels(){
    let mut l=Level::new();
    for z in -16..0{for x in 0..16{
        l.put_cell((x,z),Cell{color:0xff112233,shaded:0xff112233,..Cell::default()});
    }}
    assert!(complete_chunk(&l,(0,-1)));
    let mut out=Vec::new();
    assert_eq!(render_recorded_chunks(&l,[0.,0.,16.,16.],[8.,-8.],1.,0,&mut out),256);
    assert_eq!(out.len(),1);
    l.put_cell((0,-16),Cell::default());assert!(!complete_chunk(&l,(0,-1)));
    l.put_cell((0,-16),Cell::empty_at(0));assert!(complete_chunk(&l,(0,-1)));
    evict_clean_regions(&mut l,&HashSet::from([(0,-1)]));assert!(!complete_chunk(&l,(0,-1)));
}
#[test]fn partial_chunks_draw_only_recorded_columns_and_drag_has_same_stride(){
    let mut full=Level::new();
    for x in -16..0{for z in 0..16{
        if (x,z)!=(-1,15){full.put_cell((x,z),Cell{color:0xff112233,shaded:0xff112233,..Cell::default()});}
    }}
    let area=[0.,0.,64.,64.];let mut batch=Vec::new();
    assert!(display_sample(Some(&full),(-8,8)).is_some());
    assert!(display_sample(Some(&full),(-1,15)).is_none());
    assert_eq!(render_recorded_chunks(&full,area,[-8.,8.],1.,0,&mut batch),255);
    assert!(!batch.is_empty());
    full.put_cell((-1,15),Cell::empty_at(0));
    assert!(complete_chunk(&full,(-1,0)));
    assert!(display_sample(Some(&full),(-8,8)).is_some());
    assert!(render_recorded_chunks(&full,area,[-8.,8.],1.,0,&mut batch)>0);
    assert_eq!(render_stride(area,1.),render_stride(area,1.));
    assert_eq!(chunk_aligned(-17,-1),(-32,-1));
}
/// 真正去问宿主：一次拿一批顶面高度，再逐列找地图色。
///
/// 探过但没东西的列也写进缓存（`color = 0`），下次不再问——0.3.x 里这些列永远"缺"，
/// 每帧都把名额占掉，地图看上去一直加载不完。
fn probe_host(
    level: &mut Level,
    host: &dyn ClientHost,
    world: &LevelRef,
    key: LevelKey,
    need: &[(i32, i32)],
    band: Option<i32>,
) {
    if need.is_empty() {
        return;
    }
    let (q, mode, layer_y) = key;
    if mode==CAVE_FLOOR {
        for chunk in need.chunks(CAVE_FLOOR_SCAN) { probe_cave_floor(level,host,world,key,chunk); }
        return;
    }
    let columns: Vec<(i32, i32)> = need.iter().map(|(gx, gz)| (*gx * q, *gz * q)).collect();
    let native_colors=if mode==0&&band.is_none(){
        host.client_column_map_colors(&columns,Heightmap::WorldSurface,PROBE as u8,None).ok().filter(|v|v.len()==need.len())
    }else{None};
    let slice_states=if mode==1{
        let positions:Vec<_>=columns.iter().map(|&(x,z)|[x,layer_y,z]).collect();
        host.client_block_states(&positions).filter(|v|v.len()==need.len())
    }else{None};
    let Ok(columns) = host.client_surface_columns(&columns, Heightmap::WorldSurface) else {
        for &k in need{level.mark_missing(k);}
        return;
    };
    // A partial native response is not an authoritative empty column.
    if columns.len()!=need.len(){for &k in need{level.mark_missing(k);}return;}
    // 0.3.x 每探一格都要 host.block_states() 一次；这里整个批次只开一次。
    let states = host.block_states();
    // An air state outside the actual dimension is not a loaded observation.
    let slice_in_bounds=mode==1&&world.height(host).is_some_and(|(min,height)|height>0&&layer_y>=min&&min.checked_add(height).is_some_and(|end|layer_y<end));
    let mut air_states=HashMap::<BlockState,bool>::new();
    let mut resolved=HashMap::<u32,Option<BlockState>>::new();
    for (index,((gx, gz), column)) in need.iter().zip(columns).enumerate() {
        let (wx, wz) = (*gx * q, *gz * q);
        let Some(column) = column else {
            // 区块还没加载：记下来，隔一阵再试。
            level.mark_missing((*gx,*gz));
            continue;
        };
        let top = column.height;
        let (color, found) = if mode == 0 {
            // 地表：普通维度从顶面往下探；下界走"玩家脚上皮往下"的洞穴带。
            if let Some(colors)=native_colors.as_ref(){
                colors[index].map_or((0,top-1),|(y,rgb)|(rgb,y))
            }else if band.is_none(){
                // SurfaceColumn already contains the first state; avoid a
                // duplicate host read even on engines lacking native colours.
                let rgb=map_rgb(&states,column.block);
                if rgb!=0{(rgb,top-1)}else{column_color(host,world,&states,wx,wz,top,band)}
            }else{column_color(host,world,&states,wx,wz,top,band)}
        } else {
            // Y 层切片：只看这一层这一个方块。空气没地图色 → 这一格是空的（矿洞）。
            let state=if let Some(ids)=slice_states.as_ref(){
                ids[index].and_then(|id|*resolved.entry(id).or_insert_with(||host.block_state_from_id(id)))
            }else{world.block_state(host,[wx,layer_y,wz])};
            let Some(state)=state else {
                level.mark_missing((*gx,*gz));continue;
            };
            let color=map_rgb(&states,state);
            if color==0&&slice_in_bounds&&*air_states.entry(state).or_insert_with(||host.block_state_string(state).is_some_and(|name|is_air_name(&name))){
                insert_cell(level,key,(*gx,*gz),Cell::empty_at(layer_y));
                continue
            }
            (color, layer_y)
        };
        // 洞穴带里 `top` 存"取到色的那一格"而不是屋顶：明暗靠邻格高差算，
        // 拿屋顶当高度的话整片一样平，拿地面高度才有起伏。
        let surface = if band.is_some() && color != 0 {
            found
        } else {
            top
        };
        if mode==0&&band.is_none()&&color==0&&native_colors.is_some(){
            insert_cell(level,key,(*gx,*gz),Cell::empty_at(top));
            continue
        }
        if color==0{level.mark_missing((*gx,*gz));}
        let biome = biome_color(&column.biome);
        insert_cell(
            level,
            key,
            (*gx, *gz),
            Cell {
                y: found,
                top: surface,
                color,
                shaded: 0,
                biome,
                sky_light: column.sky_light,
                block_light: column.block_light,
                confirmed_empty:false,
            },
        );
    }
}

/// Air is a real block identity, not the absence of a map colour. Glass,
/// rails, plants and an unknown state must never create a fictional cavity.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum CaveVoxel { Air, Block(u32) }
fn is_air_name(name:&str)->bool{
    matches!(name.split('[').next().unwrap_or(""),"minecraft:air"|"minecraft:cave_air"|"minecraft:void_air")
}
/// Top-to-bottom search for the first coloured floor below open air.
/// A missing/unloaded state before that floor is not proof of an empty cave.
#[cfg(test)]
fn projected_floor(start:i32, voxels:impl IntoIterator<Item=Option<CaveVoxel>>)->Result<Option<(u32,i32)>,()>{
    projected_floor_at(start,start,voxels)
}
fn projected_floor_at(start:i32,max_floor:i32,voxels:impl IntoIterator<Item=Option<CaveVoxel>>)->Result<Option<(u32,i32)>,()>{
    let mut exposed=false;
    for (i,voxel) in voxels.into_iter().enumerate(){
        match voxel.ok_or(())?{
            CaveVoxel::Air=>exposed=true,
            CaveVoxel::Block(rgb)=>{
                if exposed&&rgb!=0&&start-i as i32<=max_floor{return Ok(Some((rgb,start-i as i32)))}
                exposed=false;
            }
        }
    }
    Ok(None)
}
/// Never sample outside the actual dimension's build height.
fn cave_window(y:i32,min:i32,height:i32)->Option<(i32,i32)>{
    if height<=0{return None}
    let end=min.checked_add(height)?.checked_sub(1)?;
    let start=y.saturating_add(CAVE_ABOVE).min(end);
    let stop=y.saturating_sub(CAVE_DEPTH).max(min);
    (start>=stop).then_some((start,stop))
}
fn mark_cave_missing(level:&mut Level,need:&[(i32,i32)]){
    for &k in need{level.mark_missing(k);}
}
/// A maximum of 32 columns and sixteen Y values per native read, plus
/// one actual underground biome and two light reads per discovered floor.
fn probe_cave_floor(level:&mut Level,host:&dyn ClientHost,world:&LevelRef,key:LevelKey,need:&[(i32,i32)]){
    let (q,_,y)=key;
    let Some((min,height))=world.height(host)else{mark_cave_missing(level,need);return};
    let Some((start,stop))=cave_window(y,min,height)else{
        // Selected Y band is outside this dimension, rather than an unknown chunk.
        for &k in need{insert_cell(level,key,k,Cell{y,top:y,..Cell::default()});}
        return;
    };
    let span=(start-stop+1) as usize;
    let mut positions=Vec::with_capacity(need.len()*span);
    for &(gx,gz) in need {
        for yy in (stop..=start).rev(){positions.push([gx*q,yy,gz*q]);}
    }
    let raw=host.client_block_states(&positions).filter(|r|r.len()==positions.len());
    // Older client builds may lack the batch operation. The per-level read
    // remains authoritative and does not generate chunks. Limit to the same
    // bounded positions and never interpret a failed read as air.
    let states=host.block_states();
    // Resolve each distinct id just once in this bounded batch.
    let mut palette=std::mem::take(&mut level.cave_palette);
    if palette.len()>4096{palette.clear();}
    let began=host.millis();
    for (index,&k) in need.iter().enumerate(){
        // Larger native batches reduce cross-WASM overhead, but old
        // clients' per-block fallback still respects the hook deadline.
        if index>0&&index%8==0&&(host.hook_budget_remaining().is_some_and(|ms|ms<15)
            ||raw.is_none()&&host.millis().saturating_sub(began)>=CAVE_FLOOR_MS){
            mark_cave_missing(level,&need[index..]);break
        }
        let p0=index*span;
        let decode=|state:BlockState|{
            let rgb=map_rgb(&states,state);
            if rgb!=0{Some(CaveVoxel::Block(rgb))}
            else {Some(if is_air_name(&host.block_state_string(state)?){CaveVoxel::Air}else{CaveVoxel::Block(0)})}
        };
        let voxels=(0..span).map(|i|{
            if let Some(ids)=raw.as_ref(){
                ids[p0+i].and_then(|id|{
                    if let Some(v)=palette.get(&id){return Some(*v)}
                    let v=decode(host.block_state_from_id(id)?)?;
                    if palette.len()<4096{palette.insert(id,v);}Some(v)
                })
            }else{
                let pos=positions[p0+i];
                if !world.is_loaded(host,pos){return None}
                world.block_state(host,pos).and_then(decode)
            }
        });
        let cell=match projected_floor_at(start,y.saturating_add(1),voxels){
            Err(())=>{mark_cave_missing(level,&[k]);continue}
            Ok(None)=>Cell::empty_at(y),
            Ok(Some((color,floor)))=>{
                let top=floor+1;
                let pos=[k.0*q,top,k.1*q];
                // Optional client light queries must not veto a genuine block
                // reading (especially in the Nether, where skylight is absent).
                let sky=world.brightness(host,LightLayer::Sky,pos).unwrap_or(0);
                let block=world.brightness(host,LightLayer::Block,pos).unwrap_or(0);
                let biome=world.client_biome(host,pos).map_or(0,|b|biome_color(&b));
                Cell{y:floor,top,color,biome,sky_light:sky.clamp(0,15) as u8,block_light:block.clamp(0,15) as u8,..Cell::default()}
            }
        };
        insert_cell(level,key,k,cell);
    }
    level.cave_palette=palette;
}

/// 写一格，顺手把明暗算好，并重算靠它吃饭的南、东两格。
///
/// 明暗在写入时算一次就存进 `shaded`：画地形时每个格子只查一次表，
/// 不用每帧再查两次邻格（0.4.0 每帧几万格 × 三次查表，是超时的另一个原因）。
fn insert_cell(level:&mut Level,layer:LevelKey,key:(i32,i32),cell:Cell){
    insert_cell_inner(level,layer,key,cell,true);
}
fn insert_cell_inner(level: &mut Level, layer: LevelKey, key: (i32, i32), mut cell: Cell, observed:bool) {
    // Generic no-colour probes (uncoloured surface, transient unknown, or
    // out-of-range Y) never erase real terrain or real confirmed emptiness.
    if !cell.recorded()&&level.cells.get(&key).is_some_and(Cell::recorded){return}
    if cell.confirmed_empty&&cell.color!=0{return}
    let shade = shade_of(level, layer, key, cell.y, cell.top);
    cell.shaded = if cell.color != 0 {
        shade_color(cell.color, shade)
    } else {
        0
    };
    let was_legacy=level.legacy_cells.remove(&key);
    if observed && cell.recorded()&&(was_legacy||level.cells.get(&key).is_none_or(|old|old.color!=cell.color||old.confirmed_empty!=cell.confirmed_empty||old.y!=cell.y||old.top!=cell.top||old.biome!=cell.biome||old.sky_light!=cell.sky_light||old.block_light!=cell.block_light)){
        level.dirty_cells.insert(key);level.dirty_tiles.insert(tile_of(key));
    }else if !observed && was_legacy{level.dirty_cells.remove(&key);}
    let mut changed=level.put_cell(key,cell)!=Some(cell);
    for neighbour in [(key.0, key.1 + 1), (key.0 + 1, key.1)] {
        let Some(other) = level.cells.get(&neighbour) else {
            continue;
        };
        let (y, top, color) = (other.y, other.top, other.color);
        if color == 0 {
            continue;
        }
        let shade = shade_of(level, layer, neighbour, y, top);
        if let Some(other) = level.cells.get_mut(&neighbour) {
            let shaded=shade_color(color,shade);changed|=other.shaded!=shaded;other.shaded=shaded;
        }
    }
    if changed{level.revision=level.revision.wrapping_add(1);}
}

/// 明暗：北、西两个邻格的高差 + 高度哈希的伪随机微扰（网格下标作键，邻格就是 ±1）。
///
/// Y 层切片是"这一层有什么"而不是地形，高差没有意义，所以整层用一个固定亮度。
fn shade_of(level: &Level, layer: LevelKey, key: (i32, i32), y: i32, top: i32) -> f32 {
    let north = level.cells.get(&(key.0, key.1 - 1)).filter(|c|c.color!=0).map_or(top, |cell| cell.top);
    let west = level.cells.get(&(key.0 - 1, key.1)).filter(|c|c.color!=0).map_or(top, |cell| cell.top);
    shade_heights(layer.1,y,top,north,west)
}

fn shade_heights(mode:u8,y:i32,top:i32,north:i32,west:i32)->f32 {
    if mode==1{return 0.9}
    let slope = top.saturating_sub(north) as f32 * 0.10 + top.saturating_sub(west) as f32 * 0.06;
    let base = 0.78 + ((y as u32).wrapping_mul(2_654_435_761) & 0xFF) as f32 / 255.0 * 0.12;
    (base + slope).clamp(0.45, 1.0)
}

/// 一格盖几个方块（采样间距），至少 1。
fn quantum(step: f64) -> i32 {
    (step.round() as i32).max(1)
}

/// 这个维度是不是"头顶上有天花板"（下界）。
///
/// 下界的 WORLD_SURFACE 高度永远指向屋顶那几层基岩，从顶面往下探三格只会拿到基岩灰，
/// 整张图就是一片死灰——这就是"下界小地图只看得见最上面基岩层"的原因。
pub(crate) fn roofed(dim: &str) -> bool {
    dim == "minecraft:the_nether"
}

/// 一列怎么取色，返回（地图色，取到的那格的 y）。
///
/// `band = None`：普通地表。从顶面往下最多 `PROBE` 格，找第一块有地图色的方块。
/// `band = Some(feet)`：有天花板的维度。从 `feet + CAVE_ABOVE` 往下最多 `CAVE_DEPTH` 格，
/// 所以看到的是"你脚下这一层的洞穴地面"，而不是屋顶。
pub(crate) fn column_color(
    host: &dyn ClientHost,
    world: &LevelRef,
    states: &BlockStates<'_>,
    x: i32,
    z: i32,
    top: i32,
    band: Option<i32>,
) -> (u32, i32) {
    match band {
        None => {
            for dy in 0..PROBE {
                let y = top - 1 - dy;
                if let Some(state) = world.block_state(host, [x, y, z]) {
                    let rgb = map_rgb(states, state);
                    if rgb != 0 {
                        return (rgb, y);
                    }
                }
            }
            (0, top - 1)
        }
        Some(feet) => {
            let start = (feet + CAVE_ABOVE).min(top - 1);
            let stop = start - CAVE_DEPTH;
            let mut y = start;
            while y > stop {
                if let Some(state) = world.block_state(host, [x, y, z]) {
                    let rgb = map_rgb(states, state);
                    if rgb != 0 {
                        return (rgb, y);
                    }
                } else {
                    break;
                }
                y -= 1;
            }
            (0, start)
        }
    }
}

/// 方块状态 → 地图色（0 = 没有）。同一种方块只问宿主一次。
pub(crate) fn map_rgb(states: &BlockStates<'_>, state: BlockState) -> u32 {
    let mut memo = lock(&MAP_RGB);
    if let Some(rgb) = memo.get(&state) {
        return *rgb;
    }
    let rgb = states.map_color(state).map(palette).unwrap_or(0);
    memo.insert(state, rgb);
    rgb
}

/// 从已采的格子算 LOD 边界：把格子按到玩家的距离分箱，最外面还有一片格子的那一箱就是边界。
/// （原 mod 的圈是服务端渲染距离；客户端版只能按自己手上这块图的边界估。）
///
/// 格子是网格下标（× 间距才是世界坐标），一层最多十几万个，所以隔一个采一个。
fn lod(cells: &HashMap<(i32, i32), Cell>, q: i32, px: f64, pz: f64) -> (f64, u64) {
    const BIN: f64 = 128.0;
    const BINS: usize = 96;
    const BIN2: f64 = BIN * BIN;
    let q = q as f64;
    let mut bins = [0u32; BINS];
    for (index, (gx, gz)) in cells.keys().enumerate() {
        if index % 2 == 1 {
            continue;
        }
        let dx = *gx as f64 * q - px;
        let dz = *gz as f64 * q - pz;
        // 用距离平方分箱，省掉每个格子一次开方。
        let bin = ((dx * dx + dz * dz) / BIN2).sqrt() as usize;
        if bin < BINS {
            bins[bin] += 1;
        }
    }
    let mut edge = 0;
    for (bin, count) in bins.iter().enumerate() {
        if *count >= 8 {
            edge = bin;
        }
    }
    let blocks = ((edge as f64 + 1.0) * BIN).max(64.0);
    let chunks = (((blocks * 2.0) / 16.0).round() as u64).pow(2);
    (blocks, chunks.max(1))
}

fn draw_circle(draw: &mut dyn DrawContext, x: f32, y: f32, radius: f32, color: u32) {
    let steps = 96;
    for i in 0..steps {
        let angle = i as f32 * std::f32::consts::TAU / steps as f32;
        let (sin, cos) = angle.sin_cos();
        draw.fill(
            [x + cos * radius - 1.0, y + sin * radius - 1.0, 2.5, 2.5],
            color,
        );
    }
}

fn draw_compass(draw: &mut dyn DrawContext, area: [f32; 4]) {
    let [rx, ry, rw, rh] = area;
    let labels: [(&str, f32, f32); 8] = [
        ("X-Z-", 0.02, 0.02),
        ("Z-", 0.48, 0.005),
        ("X+Z-", 0.90, 0.02),
        ("X-", 0.005, 0.47),
        ("X+", 0.94, 0.47),
        ("X-Z+", 0.02, 0.94),
        ("Z+", 0.48, 0.965),
        ("X+Z+", 0.90, 0.94),
    ];
    for (label, fx, fy) in labels {
        let width = draw.text_width(label);
        let x = rx + rw * fx;
        let y = ry + rh * fy;
        draw.fill([x - 3.0, y - 1.0, width + 6.0, 12.0], 0x80_00_00_00);
        draw.text(label, [x, y + 1.0], 0xFFE8_E8_E8, false);
    }
}

fn draw_bar(
    draw: &mut dyn DrawContext,
    host: &dyn ClientHost,
    screen: [f32; 2],
    pos: [f64; 3],
    view_dim: &str,
    y_known:bool,
) {
    let [bx, by, bw, bh] = bar_rect(screen);
    draw.fill([bx, by, bw, bh], BAR_BG);
    draw.fill([bx, by, bw, 1.0], PANEL_LINE);
    let x = pos[0].floor() as i32;
    let y = pos[1].floor() as i32;
    let z = pos[2].floor() as i32;
    let current_dim = lock(&STATE).current.clone();
    let dim = view_dim;
    let y_text=if y_known{y.to_string()}else{"—".into()};
    let archive=lock(&STATE).world_key.clone();
    let counterpart=wc::portal_block([x,y,z],dim,&archive);
    let y_label=if view_dim!=current_dim&&y_known{"层Y"}else{"Y"};
    let mut line1=format!("{}：X {x} {y_label} {y_text} Z {z}",dimension_name(dim));
    if let Some((dx,dz))=counterpart{
        let other=if dim=="minecraft:the_nether"{"主世界"}else{"下界"};
        line1.push_str(&format!(" · {other} X {dx} Z {dz}"));
    }
    let line1=fit_text(draw,&line1,(bw-28.).max(1.));
    draw.text(&line1, [bx + 14.0, by + bh * 0.16], TEXT, true);
    // 第二行：生物群系（短剑图标 + 金色名字），末地/下界也一样。
    let biome = if view_dim == current_dim {
        biome_at(host, [x, y.max(-64), z])
    } else {
        "—".to_string()
    };
    let icon_y = by + bh * 0.62;
    draw.fill([bx + 14.0, icon_y + 2.0, 5.0, 8.0], GOLD);
    draw.fill([bx + 12.5, icon_y, 8.0, 2.0], GOLD);
    draw.text(&biome, [bx + 28.0, icon_y], GOLD, true);
}

fn draw_panel(
    draw: &mut dyn DrawContext,
    host:&dyn ClientHost,
    screen: [f32; 2],
    points: &[waypoints::Waypoint],
    selected: Option<&str>,
    eye: [f64; 3],
    current_dim:&str,
    mouse:[f32;2],
) -> Vec<(String, [f32; 4])> {
    let [px,py,width,ph]=panel_rect(screen);
    let rect=panel_field_rect(screen);
    let mut state=lock(&PANEL_UI);
    if state.as_ref().is_none_or(|ui|ui.rect!=rect){
        let old=state.take();let last=old.as_ref().map(|ui|ui.last.clone()).unwrap_or_default();
        if let Some(mut old)=old{old.widgets.set_focus(host,None);}
        let mut widgets=Widgets::new();let field=widgets.add_text_field(TextField::new(rect,40));
        if let Some(f)=widgets.text_field_mut(field){f.set_value(&last);f.message="搜索标点".into();}
        *state=Some(PanelUi{widgets,field,rect,scroll:0,total:0,shown:0,last});
    }
    let ui=state.as_mut().unwrap();
    let query=ui.widgets.text_field(ui.field).map(|f|f.value().to_string()).unwrap_or_default();
    if query!=ui.last{ui.last=query.clone();ui.scroll=0;}
    if let Some(f)=ui.widgets.text_field_mut(ui.field){f.suggestion=query.is_empty().then(||"搜索名称 / 首字母 / 坐标".into());}
    let show_disabled=cfg::cfg().show_disabled_points;
    let mut filtered:Vec<_>=points.iter().filter(|p|panel_point_matches(p,&query,show_disabled)).collect();
    filtered.sort_by(|a,b|(a.dim!=current_dim,a.name.to_lowercase()).cmp(&(b.dim!=current_dim,b.name.to_lowercase())));
    ui.total=filtered.len();
    ui.shown=((ph-72.)/ROW_H).floor().max(1.)as usize;
    ui.scroll=ui.scroll.min(ui.total.saturating_sub(ui.shown));
    draw.fill([px, py, width, ph], PANEL_BG);
    draw.fill([px, py, width, 1.0], PANEL_LINE);
    draw.text("标点", [px + 10.0, py + 6.0], TEXT, true);
    draw.text(&format!("{}/{}",ui.total,points.len()), [px+width-55.,py+6.],TEXT_DIM,false);
    let _=ui.widgets.draw(draw,host,mouse);
    let mut rows = Vec::new();
    let mut toggles = Vec::new();
    let mut y=py+44.;
    for point in filtered.into_iter().skip(ui.scroll).take(ui.shown) {
        if y + ROW_H > py + ph - 26.0 {
            break;
        }
        if selected == Some(point.name.as_str()) {
            draw.fill([px + 3.0, y - 2.0, width - 6.0, ROW_H - 2.0], 0x80_2C_5B_39);
        }
        // 0.15.0：列表里也画真正的标点徽标（配色块 + 图标/首字母），和地图上一致。
        waypoint_badge_sized(draw, px + 13.0, y + 9.0, if point.disabled{0xFF777777}else{point.color}, point.icon, &point.name, 11.0);
        let del = [px + width - 28.0, y - 1.0, 22.0, 18.0];
        let dx = point.pos[0] - eye[0];let dz = point.pos[2] - eye[2];
        let dist=(dx*dx+dz*dz).sqrt().round() as i64;
        let distance=if point.dim.is_empty()||point.dim==current_dim{format!("{} 格",dist)}else{dimension_name(&point.dim).to_string()};
        let right=px+width-34.;
        let space=(right-(px+22.)).max(1.);
        let dist_text=fit_text(draw,&distance,(space*0.38).max(1.));
        let dist_x=right-draw.text_width(&dist_text);
        let display=if point.temporary{format!("临 · {}",point.name)}else{point.name.clone()};
        let name=fit_text(draw,&display,(dist_x-px-26.).max(1.));
        draw.text(&name,[px+22.,y+1.],if point.disabled{TEXT_DIM}else{TEXT},true);
        draw.text(&dist_text,[dist_x,y+1.],if point.disabled{TEXT_DIM}else{GOLD},true);
        let coords=fit_text(draw,&format!("{} / Y {} / {}",point.pos[0].floor()as i32,point.pos[1].floor()as i32,point.pos[2].floor()as i32),space);
        draw.text(&coords,[px+22.,y+10.],TEXT_DIM,false);
        let shown = if point.disabled { "○" } else { "✓" };
        let _ = draw.widget_button(del, &Text::literal(shown), true, hit(del,mouse));
        toggles.push((point.name.clone(), del));
        rows.push((
            point.name.clone(),
            [px + 3.0, y - 2.0, width - 32.0, ROW_H - 2.0],
        ));
        y += ROW_H;
    }
    if rows.is_empty(){draw.text(if !show_disabled&&!points.is_empty(){"无匹配启用标点"}else if query.is_empty(){"轻点地图建标点"}else{"未找到匹配标点"},[px+10.,py+48.],TEXT_DIM,false);}
    let nav=panel_nav_rects(screen);
    let _=draw.widget_button(nav[0],&Text::literal("上一页"),ui.scroll>0,hit(nav[0],mouse));
    let _=draw.widget_button(nav[1],&Text::literal("下一页"),ui.scroll+ui.shown<ui.total,hit(nav[1],mouse));
    let _=draw.widget_button(nav[2],&Text::literal(if show_disabled{"全部"}else{"启用"}),true,hit(nav[2],mouse));
    *lock(&PANEL_TOGGLE) = toggles;
    rows
}

fn wb_px(
    draw: &mut dyn DrawContext,
    x: f32,
    y: f32,
    px: f32,
    gx: f32,
    gy: f32,
    gw: f32,
    gh: f32,
    color: u32,
) {
    draw.fill(
        [
            (x + (gx - 3.5) * px).round(),
            (y + (gy - 3.5) * px).round(),
            gw * px,
            gh * px,
        ],
        color,
    );
}

/// 0.15.0：Xaero 路点图标——缩小成 1px 点阵（7×7 像素），嵌进 11px 色块里。
fn waypoint_glyph(draw: &mut dyn DrawContext, x: f32, y: f32, icon: u8) {
    let px = 1.0_f32;
    let white = 0xFF_FF_FF_FF;
    match icon {
        1 => {
            wb_px(draw, x, y, px, 3.0, 0.0, 1.0, 1.0, white);
            wb_px(draw, x, y, px, 3.0, 1.0, 1.0, 1.0, white);
            wb_px(draw, x, y, px, 1.0, 2.0, 5.0, 1.0, white);
            wb_px(draw, x, y, px, 2.0, 3.0, 3.0, 1.0, white);
            wb_px(draw, x, y, px, 2.0, 4.0, 3.0, 1.0, white);
            wb_px(draw, x, y, px, 1.0, 5.0, 2.0, 1.0, white);
            wb_px(draw, x, y, px, 4.0, 5.0, 2.0, 1.0, white);
            wb_px(draw, x, y, px, 1.0, 6.0, 1.0, 1.0, white);
            wb_px(draw, x, y, px, 5.0, 6.0, 1.0, 1.0, white);
        }
        2 => {
            wb_px(draw, x, y, px, 1.0, 1.0, 2.0, 1.0, white);
            wb_px(draw, x, y, px, 4.0, 1.0, 2.0, 1.0, white);
            wb_px(draw, x, y, px, 0.0, 2.0, 7.0, 2.0, white);
            wb_px(draw, x, y, px, 1.0, 4.0, 5.0, 1.0, white);
            wb_px(draw, x, y, px, 2.0, 5.0, 3.0, 1.0, white);
            wb_px(draw, x, y, px, 3.0, 6.0, 1.0, 1.0, white);
        }
        3 => {
            wb_px(draw, x, y, px, 1.0, 0.0, 1.0, 7.0, white);
            wb_px(draw, x, y, px, 2.0, 1.0, 4.0, 1.0, white);
            wb_px(draw, x, y, px, 2.0, 2.0, 3.0, 1.0, white);
            wb_px(draw, x, y, px, 2.0, 3.0, 1.0, 1.0, white);
        }
        4 => {
            wb_px(draw, x, y, px, 3.0, 0.0, 1.0, 1.0, white);
            wb_px(draw, x, y, px, 2.0, 1.0, 3.0, 1.0, white);
            wb_px(draw, x, y, px, 1.0, 2.0, 5.0, 1.0, white);
            wb_px(draw, x, y, px, 1.0, 3.0, 1.0, 4.0, white);
            wb_px(draw, x, y, px, 5.0, 3.0, 1.0, 4.0, white);
            wb_px(draw, x, y, px, 1.0, 6.0, 5.0, 1.0, white);
            wb_px(draw, x, y, px, 3.0, 4.0, 1.0, 2.0, 0xCC_00_00_00);
        }
        5 => {
            wb_px(draw, x, y, px, 1.0, 0.0, 5.0, 1.0, white);
            wb_px(draw, x, y, px, 0.0, 1.0, 7.0, 4.0, white);
            wb_px(draw, x, y, px, 1.0, 5.0, 5.0, 1.0, white);
            wb_px(draw, x, y, px, 1.0, 2.0, 1.0, 1.0, 0xCC_20_20_20);
            wb_px(draw, x, y, px, 5.0, 2.0, 1.0, 1.0, 0xCC_20_20_20);
            wb_px(draw, x, y, px, 2.0, 6.0, 1.0, 1.0, white);
            wb_px(draw, x, y, px, 4.0, 6.0, 1.0, 1.0, white);
        }
        6 => {
            wb_px(draw, x, y, px, 3.0, 0.0, 1.0, 1.0, white);
            wb_px(draw, x, y, px, 2.0, 1.0, 3.0, 1.0, white);
            wb_px(draw, x, y, px, 1.0, 2.0, 5.0, 1.0, white);
            wb_px(draw, x, y, px, 0.0, 3.0, 7.0, 1.0, white);
            wb_px(draw, x, y, px, 1.0, 4.0, 5.0, 1.0, white);
            wb_px(draw, x, y, px, 2.0, 5.0, 3.0, 1.0, white);
            wb_px(draw, x, y, px, 3.0, 6.0, 1.0, 1.0, white);
        }
        7 => {
            wb_px(draw, x, y, px, 3.0, 0.0, 1.0, 7.0, white);
            wb_px(draw, x, y, px, 0.0, 3.0, 7.0, 1.0, white);
        }
        _ => {}
    }
}

fn waypoint_badge(
    draw: &mut dyn DrawContext,
    x: f32,
    y: f32,
    color: u32,
    icon: u8,
    name: &str,
    picked: bool,
) {
    // 0.15.0：按用户要求把图标收小——未选中 11px、选中 13px（原来 15/18px 太大）。
    let size = if picked { 13.0 } else { 11.0 };
    waypoint_badge_sized(draw, x, y, color, icon, name, size);
}

/// 指定边长的标点徽标（地图缩略用 11px，列表/对话框预览也用这一份）。
fn waypoint_badge_sized(
    draw: &mut dyn DrawContext,
    x: f32,
    y: f32,
    color: u32,
    icon: u8,
    name: &str,
    size: f32,
) {
    let half = size * 0.5;
    let x0 = (x - half).round();
    let y0 = (y - half).round();
    draw.fill([x0, y0, size, size], color);
    if icon == 0 {
        let letter = name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default();
        let tw = draw.text_width(&letter);
        draw.text(
            &letter,
            [(x - tw * 0.5).round(), (y - 4.0).round()],
            0xFF_FF_FF_FF,
            true,
        );
    } else {
        waypoint_glyph(draw, x, y, icon);
    }
}

fn bubble(draw: &mut dyn DrawContext, x: f32, y: f32, text: &str, color: u32) {
    let width = draw.text_width(text) + 14.0;
    let bx = (x + 12.0).min(draw.size()[0] - width - 6.0);
    let by = y - 20.0;
    draw.fill([bx, by, width, 16.0], 0xF5_0A_0A_0A);
    draw.fill([bx, by, width, 1.0], color);
    draw.fill([bx, by + 15.0, width, 1.0], color);
    draw.text(text, [bx + 7.0, by + 4.0], color, false);
}

/// 0.11.6：全屏地图上的玩家位置标记直接复用引擎小地图那张原版地图装饰贴图
/// `map/decorations/player`（8×8 GUI 像素，小地图中心箭头就是它），按视角朝向旋转
/// （地图上北下南、左西右东）。不再自绘 18px 的大号矢量箭头。
fn player_direction(yaw:f32)->[f32;2]{
    let yaw=if yaw.is_finite(){yaw.to_radians()}else{0.};
    let (s,c)=yaw.sin_cos();[-s,c]
}
fn player_indicator(area:[f32;4],pos:[f32;2])->Option<([f32;2],bool)>{
    let [x,y,w,h]=area;
    if w<22.||h<22.||!pos.iter().all(|v|v.is_finite()){return None}
    let centre=[x+w/2.,y+h/2.];
    let dx=pos[0]-centre[0];let dy=pos[1]-centre[1];
    let wx=w/2.-11.;let hy=h/2.-11.;
    let factor=(wx/dx.abs().max(0.001)).min(hy/dy.abs().max(0.001)).min(1.);
    Some(([centre[0]+dx*factor,centre[1]+dy*factor],factor<1.))
}
// The arrow consists of small horizontal spans instead of an unavailable
// GUI atlas sprite or pose stack. Dark outline keeps it visible on any terrain.
fn player_marker_spans(dir:[f32;2])->Vec<(i32,i32,i32,u32)>{
    let len=dir[0].hypot(dir[1]);
    let (dx,dy)=if len.is_finite()&&len>0.001{(dir[0]/len,dir[1]/len)}else{(0.,1.)};
    let color=|x:i32,y:i32|{
        let longitudinal=x as f32*dx+y as f32*dy;
        let lateral=(x as f32*dy-y as f32*dx).abs();
        let white=longitudinal>=-4.5&&longitudinal<=5.5&&lateral<=(5.5-longitudinal)*0.47&&
            (longitudinal>=-2.0||lateral>=(-longitudinal-2.0)*0.42);
        let outline=longitudinal>=-6.&&longitudinal<=6.8&&lateral<=(6.8-longitudinal)*0.53;
        if white{0xffffffff}else if outline{0xff101010}else{0}
    };
    let mut out=vec![];
    for y in -8..=8{let mut x=-8;while x<=8{
        let c=color(x,y);let start=x;x+=1;
        while x<=8&&color(x,y)==c{x+=1;}
        if c!=0{out.push((start,y,x-start,c));}
    }}
    out
}
fn player_marker(draw:&mut dyn DrawContext,x:f32,y:f32,dir:[f32;2]){
    for (sx,sy,w,c) in player_marker_spans(dir){
        draw.fill([x.round()+sx as f32,y.round()+sy as f32,w as f32,1.],c);
    }
}
#[test]fn visible_player_arrow_and_offscreen_direction(){
    let centre=player_indicator([0.,0.,100.,80.],[50.,40.]).unwrap();assert_eq!(centre,([50.,40.],false));
    let (edge,off)=player_indicator([0.,0.,100.,80.],[150.,40.]).unwrap();
    assert!(off);assert_eq!(edge,[89.,40.]);
    for yaw in [0.,90.,180.,270.]{
        let span=player_marker_spans(player_direction(yaw));
        assert!(span.iter().any(|s|s.3==0xffffffff));
        assert!(span.iter().any(|s|s.3==0xff101010));assert!(span.len()<100);
    }
    let south=player_marker_spans(player_direction(0.));
    let north=player_marker_spans(player_direction(180.));
    assert_ne!(south,north);
    assert!(player_indicator([0.,0.,100.,80.],[f32::NAN,0.]).is_none());
}

fn menu_layout(height:f32,items:usize,lines:usize)->(f32,f32,usize){
 let available=(height-12.).max(1.);
 let count=items.max(1) as f32;
 let max_header=(available-6.-count*13.).max(0.);
 let n=lines.min(((max_header-10.).max(0.)/12.) as usize);
 let header=(10.+n as f32*12.).min(available*0.5);
 let row_h=((available-header-6.)/count).clamp(1.,22.);
 (header,row_h,n)
}
fn draw_menu(draw: &mut dyn DrawContext, screen: [f32; 2]) {
    let st = lock(&STATE);
    let Some(menu) = st.menu.as_ref() else {
        *lock(&MENU_HITS) = Vec::new();
        return;
    };
    let width = 330.0_f32.min(screen[0] - 16.0).max(1.0);
    if let Some(range)=menu.chunk_range.as_ref(){
        if !range.current_for(&view_dim_of(&st),&st.world_key){drop(st);lock(&MENU_HITS).clear();return;}
        let height=86.0_f32.min(screen[1]-12.0).max(1.0);
        let x=menu.point[0].min(screen[0]-width-6.0).max(6.0);
        let y=menu.point[1].min(screen[1]-height-6.0).max(6.0);
        draw.fill([x,y,width,height],MENU_BG);
        draw.fill([x,y,width,1.0],PANEL_LINE);
        draw.text(&range.text(),[x+8.0,y+7.0],TEXT,true);
        draw.text(&format!("{} 个区块 · {}",range.count(),dimension_name(&range.dim)),[x+8.0,y+21.0],GOLD,true);
        let copy=[x+6.0,y+38.0,width-12.0,20.0];
        let close=[x+6.0,y+60.0,width-12.0,20.0];
        draw.text("显示区块坐标范围",[copy[0]+6.0,copy[1]+5.0],TEXT,true);
        draw.text("取消",[close[0]+6.0,close[1]+5.0],TEXT,true);
        drop(st);
        *lock(&MENU_HITS)=vec![(10,copy),(11,close)];
        return;
    }
    let waypoint_menu = menu.waypoint.is_some();
    let (items, actions): (&[&str], &[u8]) = if menu.waypoint.as_deref().and_then(waypoints::find).is_some_and(|p|p.temporary){
        (&MENU_ITEMS_TEMPORARY,&MENU_ACTIONS_TEMPORARY)
    } else if waypoint_menu {
        (&MENU_ITEMS_WAYPOINT, &MENU_ACTIONS_WAYPOINT)
    } else {
        (&MENU_ITEMS, &MENU_ACTIONS)
    };
    let mut lines:Vec<(String,u32)>=Vec::new();
    if let Some(name)=&menu.waypoint{lines.push((format!("标点：{}",name.chars().take(16).collect::<String>()),GOLD));}
    lines.push((format!("X {} · Y {} · Z {}",menu.world[0],menu.world[1],menu.world[2]),TEXT));
    lines.push((menu.distance.map_or("水平距离：—（其他维度或未知）".into(),|d|format!("水平距离：{d:.1} 格")),GOLD));
    if let Some((dx,dz))=destination(menu.world,&menu.dim,&st.world_key){
        let label=if menu.dim=="minecraft:the_nether"{"主世界"}else{"下界"};
        lines.push((format!("{label} X {dx} Z {dz}（Y 待确认）"),LAVENDER));
    }
    if !waypoint_menu{lines.push((format!("区块 {} {}",menu.world[0].div_euclid(16),menu.world[2].div_euclid(16)),TEXT_DIM));}
    let (header,row_h,n)=menu_layout(screen[1],items.len(),lines.len());
    let height=header+items.len()as f32*row_h+6.;
    let x=menu.point[0].min(screen[0]-width-6.).max(6.);
    let y=menu.point[1].min(screen[1]-height-6.).max(0.);
    draw.fill([x,y,width,height],MENU_BG);
    draw.fill([x,y,width,1.],PANEL_LINE);draw.fill([x,y+height-1.,width,1.],PANEL_LINE);
    for (i,(line,color)) in lines.iter().take(n).enumerate(){
        let line=fit_text(draw,line,width-18.);
        draw.text(&line,[x+9.,y+5.+i as f32*12.],*color,true);
    }
    let sep = y + header - 8.0;
    draw.fill([x + 6.0, sep, width - 12.0, 1.0], PANEL_LINE);
    let mut hits = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let iy = y + header + index as f32 * row_h;
        let label=if actions[index]==12&&menu.waypoint.as_deref().and_then(waypoints::find).is_some_and(|p|p.disabled){"启用标点"}else{*item};
        draw.text(label, [x + 14.0, iy + (row_h-10.0).max(0.0)*0.5], 0xFF_E9_ED_F1, true);
        hits.push((actions[index], [x + 6.0, iy, width - 12.0, row_h]));
    }
    drop(st);
    *lock(&MENU_HITS) = hits;
}

fn draw_info(draw: &mut dyn DrawContext, screen: [f32; 2]) {
    let st = lock(&STATE);
    let Some(info) = st.info.as_ref() else {
        return;
    };
    let width = 360.0_f32.min(screen[0] - 20.0);
    let x = (screen[0] - width) * 0.5;
    let y = map_rect(screen)[1] + 12.0;
    draw.fill([x, y, width, 58.0], MENU_BG);
    draw.fill([x, y, width, 1.0], PANEL_LINE);
    draw.fill([x, y + 57.0, width, 1.0], PANEL_LINE);
    let cx = info.pos[0] >> 4;
    let cz = info.pos[2] >> 4;
    let rx = info.pos[0] >> 9;
    let rz = info.pos[2] >> 9;
    draw.text(
        &format!(
            "{} · 区块 {} {}   区域 {} {}",
            dimension_name(&info.dim),
            cx,
            cz,
            rx,
            rz
        ),
        [x + 12.0, y + 8.0],
        TEXT,
        true,
    );
    draw.text(
        &format!("群系：{}", info.biome),
        [x + 12.0, y + 24.0],
        GOLD,
        true,
    );
    draw.text(
        &format!("X {} Y {} Z {}  ·  点击关闭", info.pos[0], info.pos[1], info.pos[2]),
        [x + 12.0, y + 40.0],
        TEXT_DIM,
        false,
    );
}

fn draw_notice(draw: &mut dyn DrawContext, screen: [f32; 2], clock: u64) {
    let st = lock(&STATE);
    let Some((text, at)) = st.notice.as_ref() else {
        return;
    };
    if clock.saturating_sub(*at) > 160 {
        return;
    }
    let width = draw.text_width(text) + 20.0;
    let x = (screen[0] - width) * 0.5;
    let y = bar_rect(screen)[1] - 26.0;
    draw.fill([x, y, width, 18.0], 0xE0_0A_0A_0A);
    draw.text(text, [x + 10.0, y + 6.0], TEXT, true);
}

fn fit_text(draw:&dyn DrawContext,value:&str,max:f32)->String{
 let mut text=value.to_owned();
 while !text.is_empty()&&draw.text_width(&text)>max{text.pop();}
 text
}
fn layout_dialog(dialog:&mut Dialog,screen:[f32;2]){
 if dialog.screen==screen{return}
 let l=dialog_widget_rects(screen);dialog.screen=screen;
 if let Some(f)=dialog.widgets.text_field_mut(dialog.field){f.rect=l.name;}
 for(i,id)in dialog.coords.into_iter().enumerate(){if let Some(f)=dialog.widgets.text_field_mut(id){f.rect=l.coords[i];}}
 for (id,rect) in [(dialog.dim_prev,l.prev),(dialog.dim_next,l.next),(dialog.auto_button,l.auto),(dialog.save,l.save),(dialog.cancel,l.cancel)]{
  if let Some(b)=dialog.widgets.button_mut(id){b.rect=rect;}
 }
 for(i,rect)in icon_button_rects(l.rect).into_iter().enumerate(){if let Some(b)=dialog.widgets.button_mut(dialog.icon_buttons[i]){b.rect=rect;}}
}
fn jump_layout(screen:[f32;2])->([f32;4],[[f32;4];2],[f32;4],[f32;4]){
 let w=290.0_f32.min((screen[0]-12.).max(1.));let h=112.0_f32.min((screen[1]-12.).max(1.));
 let x=(screen[0]-w)*0.5;let y=(screen[1]-h)*0.5;
 let half=((w-27.)*0.5).max(1.);
 let fields=[[x+9.,y+h*0.32,half,(h*0.20).max(1.)],[x+18.+half,y+h*0.32,half,(h*0.20).max(1.)]];
 let go=[x+9.,y+h*0.73,half,(h*0.20).max(1.)];let cancel=[x+18.+half,y+h*0.73,half,(h*0.20).max(1.)];
 ([x,y,w,h],fields,go,cancel)
}
fn jump_coords(raw:[&str;2])->Option<[f64;2]>{
 let pos=[wc::parse_xz(raw[0])?,wc::parse_xz(raw[1])?];
 pos.iter().all(|x|wc::valid_block(x.floor()as i32)).then_some(pos)
}
fn layout_jump(j:&mut JumpDialog,screen:[f32;2]){
 if j.screen==screen{return}
 let (_,fields,go,cancel)=jump_layout(screen);j.screen=screen;
 for (i,id) in j.fields.into_iter().enumerate(){if let Some(f)=j.widgets.text_field_mut(id){f.rect=fields[i];}}
 if let Some(b)=j.widgets.button_mut(j.go){b.rect=go;}
 if let Some(b)=j.widgets.button_mut(j.cancel){b.rect=cancel;}
}
fn open_jump(host:&dyn ClientHost,screen:[f32;2]){
 let Some(archive)=confirmed_archive(host)else{return};
 let Some(recording_dim)=host.local_player().and_then(|p|p.level(host)).and_then(|l|l.dimension().id(host))else{return};
 panel_blur(host);
 let mut st=lock(&STATE);let dim=view_dim_of(&st);
 let Some(cache)=st.caches.get(&dim)else{return};
 let pos=[cache.center_x,cache.center_z];
 let (_,rects,go,cancel)=jump_layout(screen);
 let mut widgets=Widgets::new();
 let fields=std::array::from_fn(|i|widgets.add_text_field(TextField::new(rects[i],20)));
 for (i,id) in fields.into_iter().enumerate(){if let Some(f)=widgets.text_field_mut(id){f.set_value(&wc::format_coord(pos[i]));f.message=["X 坐标","Z 坐标"][i].into();}}
 let go=widgets.add_button(Button::new(go,Text::literal("定位")));
 let cancel=widgets.add_button(Button::new(cancel,Text::literal("取消")));
 if let Some(mut old)=st.jump.take(){old.widgets.set_focus(host,None);}
 widgets.set_focus(host,Some(fields[0]));
 st.menu=None;st.info=None;st.drag=None;st.chunk_selection=None;st.chunk_armed=false;
 st.jump=Some(JumpDialog{widgets,fields,go,cancel,archive,dim,recording_dim,screen,warning:String::new()});
}
fn cancel_jump(st:&mut Maps,host:&dyn ClientHost){
 if let Some(mut j)=st.jump.take(){j.widgets.set_focus(host,None);}
}
fn apply_jump(st:&mut Maps,archive:&str,dim:&str,pos:[f64;2])->bool{
 if st.world_key!=archive||view_dim_of(st)!=dim||st.storage_blocked||st.recovering||!pos.iter().all(|p|p.is_finite()&&wc::valid_block(p.floor()as i32)){return false}
 let Some(cache)=st.caches.get_mut(dim)else{return false};
 cache.center_x=pos[0];cache.center_z=pos[1];cache.seeded=true;cache.follow=false;
 st.selected=None;st.terrain=Terrain::new();st.dirty=true;st.menu=None;st.drag=None;st.chunk_selection=None;st.chunk_armed=false;
 true
}
fn commit_jump(host:&dyn ClientHost){
 let archive=confirmed_archive(host);
 let actual=host.local_player().and_then(|p|p.level(host)).and_then(|l|l.dimension().id(host));
 let mut st=lock(&STATE);
 let Some(j)=st.jump.as_ref()else{return};
 if archive.as_deref()!=Some(j.archive.as_str())||view_dim_of(&st)!=j.dim||actual.as_deref()!=Some(j.recording_dim.as_str()){cancel_jump(&mut st,host);return}
 let raw=j.fields.map(|id|j.widgets.text_field(id).map(|f|f.value().to_owned()).unwrap_or_default());
 let Some(pos)=jump_coords([&raw[0],&raw[1]])else{if let Some(j)=st.jump.as_mut(){j.warning="坐标无效，请输入世界边界内的数字。".into();}return};
 let key=j.archive.clone();let dim=j.dim.clone();
 let ok=apply_jump(&mut st,&key,&dim,pos);
 if ok{cancel_jump(&mut st,host);let clock=st.frames;st.notice=Some((format!("已定位 X {} Z {}（未传送）",wc::format_coord(pos[0]),wc::format_coord(pos[1])),clock));}
}
fn draw_jump(draw:&mut dyn DrawContext,host:&dyn ClientHost,screen:[f32;2],mouse:[f32;2]){
 let mut st=lock(&STATE);let dim=view_dim_of(&st);let archive=st.world_key.clone();let recording=st.current.clone();
 if st.jump.as_ref().is_some_and(|j|j.dim!=dim||j.archive!=archive||j.recording_dim!=recording){cancel_jump(&mut st,host);}
 let Some(j)=st.jump.as_mut()else{return};
 layout_jump(j,screen);
 let (r,fields,_,_)=jump_layout(screen);let [x,y,w,h]=r;
 draw.fill([0.,0.,screen[0],screen[1]],0xB0000000);draw.fill(r,PANEL_BG);
 draw.text(&fit_text(draw,&format!("坐标定位 · {}",dimension_name(&j.dim)),w-16.),[x+8.,y+5.],GOLD,true);
 for(i,label)in ["X","Z"].into_iter().enumerate(){draw.text(label,[fields[i][0],y+h*0.20],TEXT_DIM,false);}
 let msg=if j.warning.is_empty(){"只移动地图视角，不传送、不创建标点。"}else{&j.warning};
 draw.text(&fit_text(draw,msg,w-16.),[x+8.,y+h*0.58],TEXT_DIM,false);
 let _=j.widgets.draw(draw,host,mouse);
}
fn jump_outcome(j:&JumpDialog,outcome:Outcome)->DialogAction{
 match outcome{Outcome::Submitted(_)=>DialogAction::Save,Outcome::Pressed(id) if id==j.go=>DialogAction::Save,Outcome::Pressed(id) if id==j.cancel=>DialogAction::Cancel,_=>DialogAction::Stay}
}
fn draw_dialog(draw:&mut dyn DrawContext,host:&dyn ClientHost,screen:[f32;2],mouse:[f32;2]){
 let mut st=lock(&STATE);let Some(dialog)=st.dialog.as_mut()else{return};layout_dialog(dialog,screen);
 let l=dialog_widget_rects(screen);let [x,y,w,h]=l.rect;let d=l.rect;
 draw.fill([0.,0.,screen[0],screen[1]],0xB0000000);draw.fill(d,0xF41A2028);
 draw.fill([x,y,w,1.],PANEL_LINE);draw.fill([x,y+h-1.,w,1.],PANEL_LINE);
 draw.text(if dialog.editing.is_some(){"编辑标点"}else{"新建标点"},[x+8.,dialog_y(d,5.)],TEXT,true);
 for (i,label) in ["X","Y","Z"].into_iter().enumerate(){draw.text(label,[l.coords[i][0]+2.,dialog_y(d,43.)],TEXT_DIM,false);}
 let dim=if dialog.dim.is_empty(){"所有维度".to_owned()}else{format!("维度：{}",dimension_name(&dialog.dim))};
 let dim=fit_text(draw,&dim,(l.next[0]-l.prev[0]-l.prev[2]-8.).max(1.));
 draw.text(&dim,[x+(w-draw.text_width(&dim))*0.5,dialog_y(d,92.)],GOLD,true);
 let message=if dialog.warning.is_empty(){"Y 不自动换算；请核对目标高度"}else{&dialog.warning};
 let message=fit_text(draw,message,w-16.);
 draw.text(&message,[x+8.,dialog_y(d,134.)],if dialog.warning.is_empty(){TEXT_DIM}else{GOLD},false);
 for(index,r)in swatch_rects(d).into_iter().enumerate(){
  if index==dialog.color{draw.fill([r[0]-1.,r[1]-1.,r[2]+2.,r[3]+2.],0xFFF2F2F2);}
  draw.fill(r,waypoints::COLORS[index]);
 }
 draw.text("图标",[x+8.,dialog_y(d,165.)],TEXT_DIM,false);
 let _=dialog.widgets.draw(draw,host,mouse);
}
fn open_dialog(host:&dyn ClientHost,pos:[f64;3],dim:String){open_dialog_inner(host,pos,dim,None);}
fn open_edit_dialog(host:&dyn ClientHost,name:&str){
 let Some(point)=waypoints::find(name)else{return};
 open_dialog_inner(host,point.pos,point.dim.clone(),Some((point.name,point.color,point.icon)));
}
fn open_dialog_inner(host:&dyn ClientHost,pos:[f64;3],dim:String,editing:Option<(String,u32,u8)>){
 let screen=*lock(&LAST_SCREEN);if screen[0]<=0.||screen[1]<=0.{return}
 let archive=compute_world_key(host);if archive.is_empty(){return}wc::observe(host,&archive);
 let mut choices=vec!["minecraft:overworld".to_owned(),"minecraft:the_nether".to_owned(),"minecraft:the_end".to_owned()];
 let seen={lock(&STATE).dims.iter().take(64).cloned().collect::<Vec<_>>()};
 for candidate in std::iter::once(dim.clone()).chain(seen).chain(waypoints::distinct_dimensions(64)){
  if choices.len()<64&&!choices.contains(&candidate)&&(candidate.is_empty()||candidate.len()<=128&&mod_api::Identifier::parse(&candidate).is_ok()){choices.push(candidate);}
 }
 if !choices.contains(&dim){return}
 let l=dialog_widget_rects(screen);let icon=editing.as_ref().map(|(_,_,icon)|*icon).unwrap_or(0);
 let mut widgets=Widgets::new();let field=widgets.add_text_field(TextField::new(l.name,28));
 let coords=std::array::from_fn(|i|widgets.add_text_field(TextField::new(l.coords[i],18)));
 let dim_prev=widgets.add_button(Button::new(l.prev,Text::literal("<")));
 let dim_next=widgets.add_button(Button::new(l.next,Text::literal(">")));
 let auto_button=widgets.add_button(Button::new(l.auto,Text::literal("✓ 自动换算 X/Z")));
 let mut icon_buttons=Vec::new();
 for(index,rect)in icon_button_rects(l.rect).into_iter().enumerate(){
  let name=waypoints::ICON_NAMES[index];let label=if index==icon as usize{format!("✓ {}",name)}else{name.into()};
  icon_buttons.push(widgets.add_button(Button::new(rect,Text::literal(label))));
 }
 let save=widgets.add_button(Button::new(l.save,Text::literal("保存")));
 let cancel=widgets.add_button(Button::new(l.cancel,Text::literal("取消")));
 let name=editing.as_ref().map(|(n,_,_)|n.clone()).unwrap_or_else(||format!("标点 {}",waypoints::count()+1));
 if let Some(f)=widgets.text_field_mut(field){f.set_value(&name);f.message="标点名称".into();}
 for(i,id)in coords.into_iter().enumerate(){if let Some(f)=widgets.text_field_mut(id){f.set_value(&wc::format_coord(pos[i]));f.message=["X 横坐标","Y 高度","Z 纵坐标"][i].into();}}
 widgets.set_focus(host,Some(field));
 let color=editing.as_ref().and_then(|(_,old,_)|waypoints::COLORS.iter().position(|c|c==old)).unwrap_or_else(waypoints::next_color);
 lock(&STATE).dialog=Some(Dialog{widgets,field,coords,dim_prev,dim_next,auto_button,dim_choices:choices,auto:true,anchor:None,warning:String::new(),archive,screen,save,cancel,color,icon,icon_buttons,dim,editing:editing.map(|(n,_,_)|n)});
}
fn coordinate_fields(dialog:&Dialog)->[String;3]{dialog.coords.map(|id|dialog.widgets.text_field(id).map(|f|f.value().trim().to_owned()).unwrap_or_default())}
fn cycle_dialog_dim(dialog:&mut Dialog,direction:i32){
 let len=dialog.dim_choices.len();if len<2{return}
 let i=dialog.dim_choices.iter().position(|d|d==&dialog.dim).unwrap_or(0);
 let next=dialog.dim_choices[(i as i32+direction).rem_euclid(len as i32)as usize].clone();
 let raw=coordinate_fields(dialog);
 let Some(mut anchor)=wc::anchor_for(dialog.anchor.as_ref(),&dialog.dim,[raw[0].clone(),raw[2].clone()])else{
  dialog.warning="请输入有效 X/Z 再切换维度".into();return
 };
 if dialog.auto{
  let from=wc::lookup(&dialog.archive,&anchor.dim);let to=wc::lookup(&dialog.archive,&next);
  match wc::convert(anchor.pos,from,to){
   Ok((pos,observed))=>{
    let fields=pos.map(wc::format_coord);
    for(i,id)in [dialog.coords[0],dialog.coords[2]].into_iter().enumerate(){if let Some(f)=dialog.widgets.text_field_mut(id){f.set_value(&fields[i]);}}
    anchor.rendered=fields;dialog.anchor=Some(anchor);
    dialog.warning=if observed{"实际维度比例已换算；Y 请核对"}else{"按原版默认比例换算；Y 请核对"}.into();
   }
   Err(wc::ConvertError::Unknown)=>{dialog.anchor=None;dialog.warning="未知维度比例，X/Z 保持；请手动核对".into();}
   Err(wc::ConvertError::OutOfBounds)=>{dialog.warning="换算超出边界，请修改 X/Z 或关闭自动".into();return}
  }
 }else{dialog.anchor=None;dialog.warning="已保留 X/Y/Z；请核对新维度".into();}
 dialog.dim=next;
}
#[derive(Clone,Copy,PartialEq,Eq)]
enum DialogAction{Stay,Save,Cancel}
fn dialog_button(dialog:&mut Dialog,id:WidgetId)->DialogAction{
 if let Some(index)=dialog.icon_buttons.iter().position(|bid|*bid==id){
  dialog.icon=index as u8;
  for(i,bid)in dialog.icon_buttons.iter().enumerate(){
   if let Some(btn)=dialog.widgets.button_mut(*bid){let name=waypoints::ICON_NAMES[i];btn.label=Text::literal(if i==index{format!("✓ {}",name)}else{name.to_string()});}
  }
 }else if id==dialog.dim_prev{cycle_dialog_dim(dialog,-1);}
 else if id==dialog.dim_next{cycle_dialog_dim(dialog,1);}
 else if id==dialog.auto_button{
  dialog.auto=!dialog.auto;dialog.anchor=None;dialog.warning.clear();
  if let Some(btn)=dialog.widgets.button_mut(dialog.auto_button){btn.label=Text::literal(if dialog.auto{"✓ 自动换算 X/Z"}else{"保留坐标 · 手动换算"});}
 }else if id==dialog.save{return DialogAction::Save}
 else if id==dialog.cancel{return DialogAction::Cancel}
 DialogAction::Stay
}
fn commit_dialog(host:&dyn ClientHost){
 let Some(mut dialog)=lock(&STATE).dialog.take()else{return};
 if compute_world_key(host)!=dialog.archive{dialog.widgets.set_focus(host,None);say("档案已切换，未保存标点");return}
 let raw=coordinate_fields(&dialog);
 let (Some(x),Some(y),Some(z))=(wc::parse_xz(&raw[0]),wc::parse_y(&raw[1]),wc::parse_xz(&raw[2]))else{
  dialog.warning="坐标无效：请填写范围内的数字".into();lock(&STATE).dialog=Some(dialog);return
 };
 let typed=dialog.widgets.text_field(dialog.field).map(|f|f.value().trim().to_owned()).unwrap_or_default();
 let name=if typed.is_empty(){dialog.editing.clone().unwrap_or_else(||format!("标点 {}",waypoints::count()+1))}else{typed};
 let color=waypoints::COLORS[dialog.color%waypoints::COLORS.len()];let pos=[x,y,z];
 let saved=if let Some(old)=dialog.editing.as_deref(){waypoints::update(host,old,&name,pos,color,&dialog.dim,dialog.icon)}else{waypoints::add_named_icon(host,&name,pos,color,&dialog.dim,dialog.icon)};
 if let Some(saved)=saved{
  dialog.widgets.set_focus(host,None);let mut st=lock(&STATE);let clock=st.frames;st.selected=Some(saved);
  st.notice=Some((if dialog.editing.is_some(){"标点已更新"}else{"标点已保存"}.into(),clock));
 }else{dialog.warning="标点没有保存，原记录仍保留".into();lock(&STATE).dialog=Some(dialog);}
}

// ── 输入 ─────────────────────────────────────────────────────────

// 0.6.2：缩放（+/- 按钮、滚轮、键盘 -/=）整块去掉了，比例固定为 DEFAULT_SCALE。
// Y 层切片（地表 / ±1 / ±10、键盘 Y / PageUp / PageDown / ↑ / ↓）也一起去掉，
// 现按各维度的 CaveView 处理切片和坐标。

fn world_at(point: [f32; 2], dim: &str) -> [i32; 3] {
    let st = lock(&STATE);
    let screen = *lock(&LAST_SCREEN);
    let area = map_rect(screen);
    let cache = st.caches.get(dim);
    let (cx, cz, scale) = cache
        .map(|cache| (cache.center_x, cache.center_z, cache.scale))
        .unwrap_or((0.0, 0.0, DEFAULT_SCALE));
    let wx = cx + (point[0] - (area[0] + area[2] * 0.5)) as f64 * scale;
    let wz = cz + (point[1] - (area[1] + area[3] * 0.5)) as f64 * scale;
    [wx.floor() as i32, 0, wz.floor() as i32]
}

/// 菜单里的坐标要给个头上有面的 Y：先取缓存里的顶面高度，没有就用 0（外面再兜底）。
fn recorded_cave_floor(dim:&str,x:i32,z:i32)->Option<i32>{
    let st=lock(&STATE);let cache=st.caches.get(dim)?;
    let key=cache.cave.key(cache.q.max(1));
    if key.1!=CAVE_FLOOR{return None}
    let cell=cache.levels.get(&key)?.cells.get(&(grid(x as f64,key.0),grid(z as f64,key.0)))?;
    (cell.color!=0).then_some(cell.top)
}
fn surface_y(dim: &str, x: i32, z: i32) -> i32 {
    let st = lock(&STATE);
    if let Some(cache) = st.caches.get(dim) {
        let q = cache.q.max(1);
        let key=cache.cave.key(q);
        let grid_key = (grid(x as f64, q), grid(z as f64, q));
        if let Some(cell) = cache.levels.get(&key).and_then(|level| level.cells.get(&grid_key)) {
            return cell.top;
        }
    }
    drop(st);
    0
}

/// 目标这一列现在能不能算出安全的落脚 Y。
///
/// 主世界/末地问客户端区块的高度图（MotionBlockingNoLeaves：不落到树冠上）；
/// 下界 WorldSurface 永远指向基岩屋顶，改成在已加载的区块里找最近的
/// 「脚和头是空气、脚下有实心方块（避开岩浆/火）」的一格。
/// 区块还没加载就返回 None——调用方会等传送过去、区块到了之后再修正落脚点。
fn standing_y(host: &dyn ClientHost, dim: &str, x: i32, z: i32, near: i32) -> Option<i32> {
    if host.camera()?.dimension!=dim{return None}
    if roofed(dim) {
        let player = host.local_player()?;
        let world = player.level(host)?;
        if !world.is_loaded(host, [x, 64, z]) {
            return None;
        }
        let states = host.block_states();
        let air = |y: i32| -> bool {
            world
                .block_state(host, [x, y, z])
                .is_some_and(|state| map_rgb(&states, state) == 0)
        };
        let standable = |y: i32| -> bool {
            if !air(y) || !air(y + 1) {
                return false;
            }
            let Some(below) = world.block_state(host, [x, y - 1, z]) else {
                return false;
            };
            if map_rgb(&states, below) == 0 {
                return false;
            }
            // 别落在岩浆或火上面（下界常见）。
            if let Some(name) = host.block_state_string(below) {
                if name.contains("lava") || name.contains("fire") || name.contains("magma") {
                    return false;
                }
            }
            true
        };
        let start = near.clamp(4, 124);
        for y in (5..=start).rev() {
            if standable(y) {
                return Some(y);
            }
        }
        for y in (start + 1)..=125 {
            if standable(y) {
                return Some(y);
            }
        }
        return None;
    }
    host.client_surface_heights(&[(x, z)], Heightmap::MotionBlockingNoLeaves)
        .ok()?
        .into_iter()
        .next()
        .flatten()
}

fn horizontal_distance(player:[f64;3],target:[f64;2])->Option<f64>{
 let n=(target[0]-player[0]).hypot(target[1]-player[2]);n.is_finite().then_some(n)
}
fn player_distance(host:&dyn ClientHost,dim:&str,p:[f64;2])->Option<f64>{
 let player=host.local_player()?;
 if player.level(host)?.dimension().id(host)?.as_str()!=dim{return None}
 horizontal_distance(player.entity().position(host)?,p)
}
fn open_menu(host: &dyn ClientHost, point: [f32; 2]) {
    // 菜单挂在"正在看的那一维"上：在 Nether 页右键，建的就是下界路点。
    let (dim, mode, layer_y) = {
        let st = lock(&STATE);
        let dim = view_dim_of(&st);
        let cave=view_cave(&st);
        (dim, cave.mode,cave.y)
    };
    let mut world = world_at(point, &dim);
    // 这一格的顶面高度（地表层和切片层都记着），传送和建标点都拿它当默认 Y。
    let top = surface_y(&dim, world[0], world[2]);
    let fallback = if top != 0 {
        top
    } else if let Some(y)=local_y_for(host,&dim){
        y.floor() as i32
    } else {
        layer_y
    };
    let (mut tp_y, y_known);
    if mode==CAVE_FLOOR{
        // Waypoints use the recorded floor's standing height, not a roof
        // or a zero sentinel. An unknown or unsafe floor isn't confirmed.
        tp_y=recorded_cave_floor(&dim,world[0],world[2]).unwrap_or(layer_y);
        world[1]=tp_y;
        y_known=local_y_for(host,&dim).is_some()&&can_stand_at(host,world[0],world[2],tp_y)==Some(true);
    } else if mode != 0 {
        // Y 层切片：菜单上显示的就是你在看的那一层。
        world[1] = layer_y;
        // 传送时：点到空洞（矿洞）就落在这一层，点到实心就落到地表，别把人塞进石头里。
        if layer_is_solid(&dim, world[0], world[2]) {
            tp_y = top.max(fallback);
        } else {
            tp_y = layer_y;
        }
        y_known = local_y_for(host,&dim).is_some() && can_stand_at(host,world[0],world[2],tp_y)==Some(true);
    } else {
        // 0.11.3：先用客户端当前区块算精确落脚点（不再用缓存网格那一列的高度顶着，
        // 差一两格落在悬崖/树顶外就会在空中摔死）；区块没加载就先不认这个 Y。
        let exact = standing_y(host, &dim, world[0], world[2], fallback);
        tp_y = exact.unwrap_or(fallback);
        y_known = exact.is_some();
        world[1] = tp_y;
    }
    let biome = if local_y_for(host,&dim).is_some(){biome_at(host,world)}else{"—".to_string()};
    let distance=player_distance(host,&dim,[f64::from(world[0])+0.5,f64::from(world[2])+0.5]);
    *lock(&MENU_HITS) = Vec::new();
    lock(&STATE).menu = Some(Menu {
        world,
        tp_y,
        point,
        dim,
        biome,
        waypoint: None,
        y_known,
        chunk_range:None,
        distance,
    });
}

/// 0.15.0：检查目标列已加载区块里某个 Y 能不能站人：
/// 脚和头两格是空气、脚下是实心方块，且不是岩浆/火。区块没加载返回 None。
fn can_stand_at(host: &dyn ClientHost, x: i32, z: i32, y: i32) -> Option<bool> {
    let player = host.local_player()?;
    let world = player.level(host)?;
    if !world.is_loaded(host, [x, 64, z]) {
        return None;
    }
    let states = host.block_states();
    let air = |yy: i32| -> bool {
        world
            .block_state(host, [x, yy, z])
            .is_some_and(|state| map_rgb(&states, state) == 0)
    };
    if !air(y) || !air(y + 1) {
        return Some(false);
    }
    let below = world.block_state(host, [x, y - 1, z])?;
    if map_rgb(&states, below) == 0 {
        return Some(false);
    }
    if let Some(name) = host.block_state_string(below)
        && (name.contains("lava") || name.contains("fire") || name.contains("magma"))
    {
        return Some(false);
    }
    Some(true)
}

/// 0.11.3：点已有标点弹的菜单（直接传送 / 跨维度 / 删除）。
fn open_waypoint_menu(host: &dyn ClientHost, name: &str, anchor: [f32; 2]) {
    let Some(point) = waypoints::find(name) else {
        return;
    };
    let current = lock(&STATE).current.clone();
    let dim = if point.dim.is_empty() {
        current.clone()
    } else {
        point.dim.clone()
    };
    let world = [
        point.pos[0].floor() as i32,
        point.pos[1].floor() as i32,
        point.pos[2].floor() as i32,
    ];
    // 0.15.0：传送落脚点重新核对（修「创建的标点传不过去 / 传到半空摔死」）：
    // 同维度、目标区块已加载时先看标点自己存的 Y 能不能站人；不能站就退回安全高度；
    // 区块没加载或跨维度则先传临时高度，落地后由 poll_landing 补一次真实落脚点。
    let (tp_y, y_known) = if dim == current {
        let saved_ok = if can_stand_at(host, world[0], world[2], world[1]) == Some(true) {
            Some(world[1])
        } else if can_stand_at(host, world[0], world[2], world[1] + 1) == Some(true) {
            Some(world[1] + 1)
        } else {
            None
        };
        match saved_ok.or_else(|| standing_y(host, &dim, world[0], world[2], world[1])) {
            Some(y) => (y, true),
            None => (world[1], false),
        }
    } else {
        (world[1], false)
    };
    let biome = if local_y_for(host,&dim).is_some(){biome_at(host,world)}else{"—".to_string()};
    let distance=player_distance(host,&dim,[point.pos[0],point.pos[2]]);
    *lock(&MENU_HITS) = Vec::new();
    lock(&STATE).menu = Some(Menu {
        world,
        tp_y,
        point: anchor,
        dim,
        biome,
        waypoint: Some(point.name.clone()),
        y_known,
        chunk_range:None,
        distance,
    });
}

/// 当前层里这一格是不是实心（有地图色 = 有方块）。
fn layer_is_solid(dim: &str, x: i32, z: i32) -> bool {
    let st = lock(&STATE);
    let Some(cache) = st.caches.get(dim) else {
        return true;
    };
    let key=cache.cave.key(cache.q.max(1));
    let grid_key = (grid(x as f64, key.0), grid(z as f64, key.0));
    cache
        .levels
        .get(&key)
        .and_then(|level| level.cells.get(&grid_key))
        .map_or(true, |cell| cell.color != 0)
}

fn center_waypoint(name:&str){
 let Some(point)=waypoints::find(name)else{return};let mut st=lock(&STATE);
 let dim=if point.dim.is_empty(){st.current.clone()}else{point.dim.clone()};
 if !st.dims.contains(&dim){st.dims.push(dim.clone());}
 let dims=all_tab_dims(&st);
 if let Some(index)=dims.iter().position(|v|v==&dim){
  st.tab=index.min(u8::MAX as usize)as u8;st.tab_page=index.saturating_sub(3).min(dims.len().saturating_sub(4));
 }
 let cache=st.caches.entry(dim.clone()).or_insert_with(||DimCache::for_dim(&dim));
 cache.center_x=point.pos[0];cache.center_z=point.pos[2];cache.follow=false;cache.seeded=true;
 st.terrain=Terrain::new();st.selected=Some(name.to_string());st.dirty=true;
  st.drag=None;st.chunk_selection=None;st.chunk_armed=false;
}
fn toggle_point(host:&dyn ClientHost,name:&str){
    match waypoints::toggle_disabled(host,name){
        Some(disabled)=>{if disabled{let mut st=lock(&STATE);if st.selected.as_deref()==Some(name){st.selected=None;}}
            say(if disabled{"标点已禁用（保留记录）"}else{"标点已启用"});},
        None=>say("标点状态保存失败，原记录保留"),
    }
    lock(&PANEL_ROWS).clear();lock(&PANEL_TOGGLE).clear();lock(&MARKS).clear();
}
fn run_menu(host: &dyn ClientHost, action: u8) {
    let (menu, current, archive) = {
        let mut st = lock(&STATE);
        (st.menu.take(), st.current.clone(),st.world_key.clone())
    };
    let Some(menu) = menu else {
        return;
    };
    if let Some(range)=menu.chunk_range {
        let mut st=lock(&STATE);
        let valid=range.current_for(&view_dim_of(&st),&archive);
        st.chunk_selection=None;st.chunk_armed=false;
        drop(st);
        if action==10&&valid{
            let text=format!("{} · {}",dimension_name(&range.dim),range.text());
            say(&text);
        }
        return;
    }
    match action {
        13=>{if world_ready(host){let pos=[menu.world[0] as f64+0.5,menu.world[1] as f64,menu.world[2] as f64+0.5];
            if let Some(name)=waypoints::add_temporary(host,pos,&menu.dim){say(&format!("已建立 {name}（不写入存档）"));}else{say("无法建立临时标点");}}},
        14=>{if let Some(name)=menu.waypoint{if waypoints::make_permanent(host,&name).is_some(){say("已保存为永久标点");}else{say("保存失败，保留临时标点");}}},
        12=>{if let Some(name)=menu.waypoint{toggle_point(host,&name);}},
        9=>{let mut st=lock(&STATE);st.chunk_selection=None;st.drag=None;st.chunk_armed=true;}
        8=>{if let Some(name)=menu.waypoint{center_waypoint(&name);say("已定位标点（未传送）");}},
        0 => {
            lock(&STATE).info = Some(Info {
                pos: menu.world,
                dim: menu.dim,
                biome: menu.biome,
            });
        }
        1 => {
            // 创建标点：名字 + 颜色 + Y 层级都在对话框里选。
            let pos = [
                menu.world[0] as f64 + 0.5,
                menu.world[1] as f64,
                menu.world[2] as f64 + 0.5,
            ];
            open_dialog(host, pos, menu.dim.clone());
        }
        2 => {
            // 传送到对应维度（主世界 ↔ 下界 1:8 换算后的位置）。
            if let Some((dx, dz)) = destination(menu.world, &menu.dim, &archive) {
                let target = other_dimension(&menu.dim);
                // 0.15.0：跨维度坐标换算是另一维的位置，Y 一定要到对面重新找落脚点，
                // 不能拿这一维的 Y 或标点原维度的 Y 直接用（否则会半空摔死/卡进方块）。
                teleport([dx, menu.tp_y, dz], target, &current, false);
            } else {
                say("该维度没有有效的对应坐标");
            }
        }
        4 => {
            // 删除这个标点。
            if let Some(name) = menu.waypoint {
                match waypoints::remove(host, &name) {
                    Some(gone) => {
                        let mut st = lock(&STATE);
                        if st.selected.as_deref() == Some(gone.name.as_str()) {
                            st.selected = None;
                        }
                        drop(st);
                        say(&format!("已删除 {}", gone.name));
                    }
                    None => say("标点未删除（原记录保留）"),
                }
            }
        }
        5 => {
            // 0.12.0：编辑标点（改名 / 改 Y / 换色 / 换维度）。
            if let Some(name) = menu.waypoint {
                open_edit_dialog(host, &name);
            }
        }
        6 => {
            // 0.14.0：轮换标点图标（Xaero 风格点阵图标）。
            if let Some(name) = menu.waypoint
                && let Some(icon) = waypoints::cycle_icon(host, &name)
            {
                say(&format!(
                    "标点图标：{}",
                    waypoints::ICON_NAMES[icon as usize]
                ));
            }
        }
        7 => {
            // 0.14.0：把坐标 / 标点分享到聊天栏。
            let label = menu
                .waypoint
                .as_ref()
                .map(|name| format!("标点「{}」", name))
                .unwrap_or_else(|| "坐标".to_string());
            let line = format!(
                "[小地图] {} 位于 {}：X {} Y {} Z {}",
                label,
                dimension_name(&menu.dim),
                menu.world[0],
                menu.world[1],
                menu.world[2]
            );
            queue_teleport(line);
            say("已分享到聊天栏");
        }
        3 => {
            // 传送到这里：点的就是这个维度里的这个坐标。
            teleport(
                [menu.world[0], menu.tp_y, menu.world[2]],
                &menu.dim,
                &current,
                menu.y_known,
            );
        }
        _=>{},
    }
}

/// `minecraft:overworld` → `minecraft:the_nether`，反之亦然；末地没有对应维度。
fn other_dimension(dim: &str) -> &str {
    match dim {
        "minecraft:the_nether" => "minecraft:overworld",
        _ => "minecraft:the_nether",
    }
}

/// 传送时 Y 还不知道（目标区块没加载 / 跨维度）时先落的临时高度：
/// 够高，让客户端在区块加载完成前有足够时间用 `poll_landing` 修正到真正的落脚点。
const PROVISIONAL_TP_Y: i32 = 100;

/// 还没修正落脚点的传送（区块到了就补一次 `/tp` 到真正的安全高度）。
struct Landing {
    x: i32,
    z: i32,
    dim: String,
    ticks: u32,
}

static LANDING: Mutex<Option<Landing>> = Mutex::new(None);

/// 真的把人传过去：等同玩家自己在聊天栏敲 `/tp`。
///
/// 跨维度要先 `/execute in <维度> run ...`，否则服务端会把坐标当成当前维度的。
/// 命令放进 `PENDING_TP`，由 tick 里带 `&mut` 的宿主发出去（输入钩子只有 `&`）。
/// `known_y` 为 false 时（地图点到了没加载的区块、或跨维度换算的坐标），
/// 用临时高度先传，记一笔 `LANDING`，等目标区块加载出高度图再落到地面，免得在半空摔死。
fn teleport(world: [i32; 3], dim: &str, current: &str, known_y: bool) {
    if !wc::valid_block(world[0])||!wc::valid_block(world[2])||mod_api::Identifier::parse(dim).is_err(){say("目标坐标或维度无效，未传送");return}
    let y = if known_y { world[1] } else { PROVISIONAL_TP_Y };
    let line = if dim == current || current.is_empty() {
        format!("/tp @s {} {} {}", wc::block_center(world[0]), y, wc::block_center(world[2]))
    } else {
        format!(
            "/execute in {} run tp @s {} {} {}",
            dim, wc::block_center(world[0]), y, wc::block_center(world[2])
        )
    };
    queue_teleport(line);
    *lock(&LANDING)=None;
    if !known_y {
        *lock(&LANDING) = Some(Landing {
            x: world[0],
            z: world[2],
            dim: dim.to_string(),
            ticks: 0,
        });
    }
    // 传送完就关地图，不然人已经落地了屏幕还盖着。
    request_close();
}

/// 0.11.3：传送落地修正。每 tick 看目标列在客户端这边有没有区块数据；
/// 一拿到高度图/落脚层就补发一次 `/tp @s x y z`（传送本身会清摔落距离，不会摔死）。
pub(crate) fn poll_landing(host: &mut dyn ClientHost) {
    let Some(mut land) = lock(&LANDING).take() else {
        return;
    };
    land.ticks += 1;
    let wait_more = |ticks: u32, limit: u32| -> bool { ticks < limit };
    let Some(camera) = host.camera() else {
        if wait_more(land.ticks, 200) {
            *lock(&LANDING) = Some(land);
        }
        return;
    };
    if camera.dimension != land.dim {
        if wait_more(land.ticks, 200) {
            *lock(&LANDING) = Some(land);
        }
        return;
    }
    let dx = camera.position[0] - (land.x as f64 + 0.5);
    let dz = camera.position[2] - (land.z as f64 + 0.5);
    if dx * dx + dz * dz > 32.0 * 32.0 {
        // 还没到目的地（或者这一步传送没生效）：最多等 5 秒。
        if wait_more(land.ticks, 100) {
            *lock(&LANDING) = Some(land);
        }
        return;
    }
    let near = camera.position[1].floor() as i32;
    if let Some(y) = standing_y(host, &land.dim, land.x, land.z, near) {
        let line = format!("/tp @s {} {} {}", wc::block_center(land.x), y, wc::block_center(land.z));
        let _ = host.send_chat(&line);
        return;
    }
    if wait_more(land.ticks, 200) {
        *lock(&LANDING) = Some(land);
    }
}

fn say(text: &str) {
    let mut st = lock(&STATE);
    let clock = st.frames;
    st.notice = Some((text.to_string(), clock));
}

pub(crate) fn mouse_pressed(
    host: &dyn ClientHost,
    event: &mut ScreenMouseButtonPressedPreEvent<'_>,
) -> Flow {
    if !is_open(host) {
        return Flow::Continue;
    }
    if recent(host){event.cancelled=true;return Flow::Cancel}
    let screen = [event.screen.rect[2], event.screen.rect[3]];
    *lock(&LAST_SCREEN) = screen;
    let point = event.screen.mouse;
    let button = event.button;
    if gui_hidden()&&view_ready(host){
        if button==0&&GUI_HIDDEN.load(Ordering::Relaxed)==2&&hit(reveal_rect(screen),point){
            toggle_map_gui(host,2);
        }else if button==0{
            start_map_drag(&mut lock(&STATE),point,screen,0);
        }
        event.cancelled=true;return Flow::Cancel
    }
    if crate::radar::menu_click(host,screen,point,button as i32){event.cancelled=true;return Flow::Cancel;}
    if crate::profiles::mouse_pressed(host,screen,point,button,event.modifiers){event.cancelled=true;return Flow::Cancel;}
    if !view_ready(host){
        if hit(side_rects(screen)[0],point){request_close();}
        else if button==0&&hit(tool_rect(12),point){crate::profiles::open(host,screen);}
        else if button==0&&hit(tool_rect(14),point)&&export::active(){export::cancel();}
        event.cancelled=true;return Flow::Cancel;
    }

    {
      let mut st=lock(&STATE);
      if let Some(j)=st.jump.as_mut(){
          layout_jump(j,screen);
          let outcome=j.widgets.mouse_pressed(host,point,button,event.modifiers);
          match jump_outcome(j,outcome){
              DialogAction::Save=>{drop(st);commit_jump(host);}
              DialogAction::Cancel=>cancel_jump(&mut st,host),
              DialogAction::Stay=>{}
          }
          event.cancelled=true;return Flow::Cancel;
      }
    }
    if button==0&&hit(chunk_arm_rect(screen),point)&&lock(&STATE).chunk_armed{
        let mut st=lock(&STATE);st.chunk_armed=false;st.chunk_selection=None;st.drag=None;
        event.cancelled=true;return Flow::Cancel;
    }

    // 对话框开着：它吃掉全部输入。
    {
        let mut st = lock(&STATE);
        if let Some(dialog) = st.dialog.as_mut() {
            layout_dialog(dialog,screen);
            let swatches = swatch_rects(dialog_rect(screen));
            for (index, swatch) in swatches.iter().enumerate() {
                if hit(*swatch, point) {
                    dialog.color = index;
                    event.cancelled = true;
                    return Flow::Cancel;
                }
            }
            let outcome = dialog.widgets.mouse_pressed(host, point, button, event.modifiers);
            if let Outcome::Pressed(id)=outcome {
                match dialog_button(dialog,id){
                 DialogAction::Save=>{drop(st);commit_dialog(host);event.cancelled=true;return Flow::Cancel;}
                 DialogAction::Cancel=>{dialog.widgets.set_focus(host,None);st.dialog=None;}
                 DialogAction::Stay=>{}
                }
            }
            event.cancelled = true;
            return Flow::Cancel;
        }
    }

    // 菜单开着：点条目执行，点别处收起。
    let menu_open = lock(&STATE).menu.is_some();
    if menu_open {
        let mut hit_action = None;
        for (action, rect) in lock(&MENU_HITS).iter() {
            if hit(*rect, point) {
                hit_action = Some(*action);
                break;
            }
        }
        if let Some(action) = hit_action {
            run_menu(host, action);
        } else {
            let mut st=lock(&STATE);st.menu=None;st.info=None;st.chunk_selection=None;
        }
        event.cancelled = true;
        return Flow::Cancel;
    }
    if lock(&STATE).info.is_some() {
        lock(&STATE).info = None;
        event.cancelled = true;
        return Flow::Cancel;
    }

    if !gui_hidden()&&lock(&STATE).list_open {
        if let Some(ui)=lock(&PANEL_UI).as_mut(){
            if hit(ui.rect,point) {
                let result=ui.widgets.mouse_pressed(host,point,button,event.modifiers);
                if result.handled(){event.cancelled=true;return Flow::Cancel;}
            }else{ui.widgets.set_focus(host,None);}
            let nav=panel_nav_rects(screen);
            if button==0&&hit(nav[0],point){panel_move(ui,-(ui.shown.max(1)as i32));event.cancelled=true;return Flow::Cancel;}
            if button==0&&hit(nav[1],point){panel_move(ui,ui.shown.max(1)as i32);event.cancelled=true;return Flow::Cancel;}
            if button==0&&hit(nav[2],point){if cfg::toggle_disabled_list(host){ui.scroll=0;lock(&PANEL_ROWS).clear();lock(&PANEL_TOGGLE).clear();}else{say("路点列表设置保存失败");}event.cancelled=true;return Flow::Cancel;}
        }
    }
    // Right-click on a waypoint opens its menu immediately; otherwise ARM a
    // drag. Release without movement opens the coordinate menu, actual drag
    // selects chunks. Do not let right-click bypass start_map_drag.
    if button==1{
        let picked=lock(&PANEL_ROWS).iter().find(|(_,r)|hit(*r,point)).map(|(n,_)|n.clone())
            .or_else(||lock(&MARKS).iter().find(|(_,r)|hit(*r,point)).map(|(n,_)|n.clone()));
        if let Some(name)=picked{
            {let mut st=lock(&STATE);st.selected=Some(name.clone());st.drag=None;st.chunk_selection=None;st.chunk_armed=false;}
            open_waypoint_menu(host,&name,point);
        }else if !(lock(&STATE).list_open&&hit(panel_rect(screen),point)){
            start_map_drag(&mut lock(&STATE),point,screen,1);
        }
        event.cancelled=true;return Flow::Cancel;
    }
    if button != 0 {
        return Flow::Continue;
    }
    if hit(tool_rect(19),point){panel_blur(host);lock(&STATE).drag=None;crate::radar::open_menu(host);event.cancelled=true;return Flow::Cancel;}
    if hit(tool_rect(18),point){toggle_map_gui(host,2);event.cancelled=true;return Flow::Cancel;}
    if hit(tool_rect(12),point){panel_blur(host);crate::profiles::open(host,screen);event.cancelled=true;return Flow::Cancel;}
    if hit(tool_rect(13),point){if !cfg::toggle_footsteps(host){say("足迹设置保存失败，已保留原设置");}event.cancelled=true;return Flow::Cancel;}
    if hit(tool_rect(14),point){panel_blur(host);export::toggle(host);event.cancelled=true;return Flow::Cancel;}
    if hit(tool_rect(15),point){open_jump(host,screen);event.cancelled=true;return Flow::Cancel;}
    if hit(tool_rect(16),point){
        let mut st=lock(&STATE);st.show_waypoints=!st.show_waypoints;
        if !st.show_waypoints{lock(&MARKS).clear();}
        event.cancelled=true;return Flow::Cancel;
    }
    if hit(tool_rect(17),point){
        let actual=host.local_player().and_then(|p|Some((p.level(host)?.dimension().id(host)?,p.entity().position(host)?)));
        let mut st=lock(&STATE);let dim=view_dim_of(&st);
        if let Some((current,pos))=actual.filter(|(current,_)|*current==dim){
            if let Some(c)=st.caches.get_mut(&current){
              c.follow=!c.follow;if c.follow{c.center_x=pos[0];c.center_z=pos[2];c.seeded=true;}
              st.dirty=true;
            }
        }
        event.cancelled=true;return Flow::Cancel;
    }

    // 右上角一列：关闭、标点列表、回到玩家。
    let side = side_rects(screen);
    if hit(side[0], point) {
        request_close();
        event.cancelled = true;
        return Flow::Cancel;
    }
    if hit(side[1], point) {
        let mut st = lock(&STATE);
        st.list_open = !st.list_open;
        let closed=!st.list_open;drop(st);if closed{panel_blur(host);lock(&PANEL_ROWS).clear();lock(&PANEL_TOGGLE).clear();}
        event.cancelled = true;
        return Flow::Cancel;
    }
    if hit(side[2], point) {
        switch_tab(host, 0);
        let dim = lock(&STATE).current.clone();
        if let Some(cache) = lock(&STATE).caches.get_mut(&dim) {
            if let Some(camera) = host.camera() {
                cache.center_x = camera.position[0];
                cache.center_z = camera.position[2];
            }
            cache.follow = true;
            cache.seeded = true;
        }
        say("已回到玩家");
        event.cancelled = true;
        return Flow::Cancel;
    }
    // 0.13.0：顶部维度页签 + 超过 4 个时的左右翻页。
    let (tab_total, tab_page_now) = {
        let st = lock(&STATE);
        (all_tab_dims(&st).len(), st.tab_page)
    };
    if tab_total > 4 {
        let (left, right) = tab_arrow_rects(screen, tab_total);
        if let Some(left) = left
            && hit(left, point)
        {
            let mut st = lock(&STATE);
            st.tab_page = st.tab_page.saturating_sub(1);
            drop(st);
            event.cancelled = true;
            return Flow::Cancel;
        }
        if let Some(right) = right
            && hit(right, point)
        {
            let mut st = lock(&STATE);
            let max_page = tab_total.saturating_sub(4);
            st.tab_page = (st.tab_page + 1).min(max_page);
            drop(st);
            event.cancelled = true;
            return Flow::Cancel;
        }
    }
    let (tabs, page) = tab_rects(screen, tab_total, tab_page_now);
    for (slot, rect) in tabs.iter().enumerate() {
        if hit(*rect, point) {
            switch_tab(host, (page + slot) as u8);
            event.cancelled = true;
            return Flow::Cancel;
        }
    }
    // 0.12.0：右上缩小 / 放大 / 区块网格。
    let zoom = zoom_rects(screen);
    if hit(zoom[0], point) {
        let mut st = lock(&STATE);
        zoom_current(&mut st, screen, Some(point), 1.25);
        drop(st);
        event.cancelled = true;
        return Flow::Cancel;
    }
    if hit(zoom[1], point) {
        let mut st = lock(&STATE);
        zoom_current(&mut st, screen, Some(point), 0.8);
        drop(st);
        event.cancelled = true;
        return Flow::Cancel;
    }
    if hit(grid_rect(screen), point) {
        let mut st = lock(&STATE);
        st.grid = !st.grid;
        drop(st);
        event.cancelled = true;
        return Flow::Cancel;
    }
    // 0.12.0：洞穴模式开关与 Y 层 ±8。
    if hit(layer_toggle_rect(), point) {
        toggle_layer(host);
        event.cancelled = true;
        return Flow::Cancel;
    }
    if hit(layer_minus_rect(), point) && view_cave(&lock(&STATE)).mode != 0 {
        step_layer(-8);
        event.cancelled = true;
        return Flow::Cancel;
    }
    if hit(layer_plus_rect(), point) && view_cave(&lock(&STATE)).mode != 0 {
        step_layer(8);
        event.cancelled = true;
        return Flow::Cancel;
    }
    // 0.15.0：洞穴模式「自动」开关（自动跟随玩家高度选层）。
    if hit(auto_layer_rect(), point) && view_cave(&lock(&STATE)).mode != 0 {
        toggle_layer_auto(host);
        event.cancelled = true;
        return Flow::Cancel;
    }
    if hit(color_mode_rect(), point) {
        cycle_color_mode();
        event.cancelled = true;
        return Flow::Cancel;
    }
    if hit(slime_rect(), point) {
        toggle_slime();
        event.cancelled = true;
        return Flow::Cancel;
    }
    // 路点行右侧启停按钮，不会删除记录。
    let del = {
        let dels = lock(&PANEL_TOGGLE);
        dels.iter()
            .find(|(_, rect)| hit(*rect, point))
            .map(|(name, _)| name.clone())
    };
    let list_open=lock(&STATE).list_open;
    if button==0 && list_open && let Some(name) = del {
        toggle_point(host,&name);
        event.cancelled = true;
        return Flow::Cancel;
    }

    // 路点列表里的一行、或者地图上的徽标：选中。
    let picked = {
        let rows = lock(&PANEL_ROWS);
        rows.iter()
            .find(|(_, rect)| hit(*rect, point))
            .map(|(name, _)| name.clone())
    }
    .or_else(|| {
        let marks = lock(&MARKS);
        marks
            .iter()
            .find(|(_, rect)| hit(*rect, point))
            .map(|(name, _)| name.clone())
    });
    if let Some(name) = picked {
        // 0.11.3：点标点（面板行或地图徽标）不光选中，还弹出标点菜单——可直接传送。
        {let mut st=lock(&STATE);st.selected=Some(name.clone());st.drag=None;st.chunk_selection=None;st.chunk_armed=false;}
        open_waypoint_menu(host, &name, point);
        event.cancelled = true;
        return Flow::Cancel;
    }

    if lock(&STATE).list_open&&hit(panel_rect(screen),point){event.cancelled=true;return Flow::Cancel;}
    start_map_drag(&mut lock(&STATE),point,screen,button as i32);
    event.cancelled = true;
    Flow::Cancel
}

fn finish_map_drag(st:&mut Maps,point:[f32;2],screen:[f32;2],button:i32)->Option<[f32;2]>{
 if st.drag.as_ref().is_some_and(|d|d.button!=button){return None}
 match st.drag.take(){
  Some(drag) if drag.chunk.is_some()&&(drag.moved||drag.touch_selection)=>{
    let mut range=drag.chunk.unwrap();let dim=view_dim_of(st);
    if range.current_for(&dim,&st.world_key){
      if let Some(c)=st.caches.get(&dim){
          if let Some(end)=chunk_at_view(point,map_rect(screen),c.center_x,c.center_z,c.scale){range.to=end;}
      }
      st.chunk_selection=Some(range.clone());
      *lock(&MENU_HITS)=Vec::new();
      st.menu=Some(Menu{world:[0;3],tp_y:0,point,dim,biome:String::new(),waypoint:None,y_known:false,chunk_range:Some(range),distance:None});
    }
    None
  },
  Some(drag) if !drag.moved=>Some(drag.from),
  _=>None
 }
}
pub(crate) fn mouse_released(
    host: &dyn ClientHost,
    event: &mut ScreenMouseButtonReleasedPreEvent<'_>,
) -> Flow {
    if !is_open(host) {
        return Flow::Continue;
    }
    if recent(host){event.cancelled=true;return Flow::Cancel}
    if gui_hidden(){
        let mut st=lock(&STATE);if st.drag.as_ref().is_some_and(|d|d.button==event.button as i32){st.drag=None;}
        event.cancelled=true;return Flow::Cancel;
    }
    if crate::radar::menu_open(){event.cancelled=true;return Flow::Cancel;}
    if crate::profiles::mouse_released(event.button){event.cancelled=true;return Flow::Cancel;}
    if !view_ready(host){event.cancelled=true;return Flow::Cancel;}
    {
        let mut st = lock(&STATE);
        if let Some(j)=st.jump.as_mut(){let _=j.widgets.mouse_released(event.button);event.cancelled=true;return Flow::Cancel;}
        if let Some(dialog) = st.dialog.as_mut() {
            let outcome = dialog.widgets.mouse_released(event.button);
            if outcome.handled() {
                event.cancelled = true;
            }
            event.cancelled = true;
            return Flow::Cancel;
        }
    }
    let tap=finish_map_drag(&mut lock(&STATE),event.screen.mouse,[event.screen.rect[2],event.screen.rect[3]],event.button as i32);
    // 触屏没有右键：轻点（没拖动）就是原 mod 的长按/右键菜单。
    if let Some(point) = tap {
        open_menu(host, point);
    }
    event.cancelled = true;
    Flow::Cancel
}

pub(crate) fn mouse_dragged(host: &dyn ClientHost, event: &mut ScreenMouseDraggedPreEvent<'_>) -> Flow {
    if !is_open(host) {
        return Flow::Continue;
    }
    if gui_hidden()&&!lock(&STATE).drag.as_ref().is_some_and(|d|d.button==event.button as i32){event.cancelled=true;return Flow::Cancel;}
    if crate::radar::menu_open(){event.cancelled=true;return Flow::Cancel;}
    if crate::profiles::mouse_dragged(host,event.screen.mouse,event.button){event.cancelled=true;return Flow::Cancel;}
    if !view_ready(host){event.cancelled=true;return Flow::Cancel;}
    {
        let mut st = lock(&STATE);
        if let Some(j)=st.jump.as_mut(){let _=j.widgets.mouse_dragged(host,event.screen.mouse,event.button);event.cancelled=true;return Flow::Cancel;}
        if let Some(dialog) = st.dialog.as_mut() {
            let outcome = dialog.widgets.mouse_dragged(host, event.screen.mouse, event.button);
            if outcome.handled() {
                event.cancelled = true;
            }
            event.cancelled = true;
            return Flow::Cancel;
        }
        if st.menu.is_some() {
            return Flow::Continue;
        }
        let Some((from,was_moved,button,chunk,touch))=st.drag.as_ref().map(|d|(d.from,d.moved,d.button,d.chunk.clone(),d.touch_selection))else{return Flow::Continue;};
        if button!=event.button as i32{event.cancelled=true;return Flow::Cancel;}
        if let Some(mut range)=chunk{
            let moved=was_moved||(event.screen.mouse[0]-from[0]).abs()+(event.screen.mouse[1]-from[1]).abs()>2.0;
            let dim=view_dim_of(&st);
            if !range.current_for(&dim,&st.world_key){st.drag=None;st.chunk_selection=None;event.cancelled=true;return Flow::Cancel;}
            if moved||touch{
                if let Some(c)=st.caches.get_mut(&dim){
                    let area=map_rect([event.screen.rect[2],event.screen.rect[3]]);
                    if let Some(end)=chunk_at_view(event.screen.mouse,area,c.center_x,c.center_z,c.scale){range.to=end;c.follow=false;}
                }
                st.chunk_selection=Some(range.clone());
            }
            if let Some(d)=st.drag.as_mut(){d.moved=moved;d.chunk=Some(range);}
            event.cancelled=true;return Flow::Cancel;
        }
        // 0.8.0：手指按住地图划动 = 平移视野（地图跟手走，往左划看东边）。
        // 0.8.6：起步阈值从 3 像素收到 2 像素，稍微一动就跟手，不用"先按住再拖"。
        let dx = (event.screen.mouse[0] - from[0]) as f64;
        let dz = (event.screen.mouse[1] - from[1]) as f64;
        let moved = was_moved || dx.abs() + dz.abs() > 2.0;
        if moved {
            let dim = view_dim_of(&st);
            if let Some(cache) = st.caches.get_mut(&dim) {
                let scale = cache.scale.max(0.01);
                // 屏幕往右拖 → 中心往西移。乘 scale 让地图跟手刚好一个像素一个像素。
                cache.center_x -= dx * scale;
                cache.center_z -= dz * scale;
                cache.follow = false;
            }
        }
        if let Some(drag) = st.drag.as_mut() {
            drag.moved = moved;
            if moved{drag.from=event.screen.mouse;}
        }
    }
    event.cancelled = true;
    Flow::Cancel
}

pub(crate) fn mouse_scrolled(host: &dyn ClientHost, event: &mut ScreenMouseScrolledPreEvent<'_>) -> Flow {
    if !is_open(host) {
        return Flow::Continue;
    }
    if crate::radar::menu_open(){event.cancelled=true;return Flow::Cancel;}
    if crate::profiles::scroll([event.screen.rect[2],event.screen.rect[3]],event.scroll[1] as f64){event.cancelled=true;return Flow::Cancel;}
    if !view_ready(host){event.cancelled=true;return Flow::Cancel;}
    {let st=lock(&STATE);if st.dialog.is_some()||st.jump.is_some(){event.cancelled=true;return Flow::Cancel;}}
    if lock(&STATE).drag.as_ref().is_some_and(|d|d.chunk.is_some()){
        event.cancelled=true;return Flow::Cancel;
    }
    if !gui_hidden()&&lock(&STATE).list_open&&hit(panel_rect([event.screen.rect[2],event.screen.rect[3]]),event.screen.mouse){
        if let Some(ui)=lock(&PANEL_UI).as_mut(){panel_move(ui,-(event.scroll[1].signum()as i32));}
        event.cancelled=true;return Flow::Cancel;
    }
    // 0.12.0：滚轮自由缩放（以鼠标位置为锚点；跟随玩家时以玩家为中心）。
    let amount = (event.scroll[1] as f64).clamp(-5.0, 5.0);
    if amount.abs() > 1e-6 {
        let screen = [event.screen.rect[2], event.screen.rect[3]];
        let point = event.screen.mouse;
        let area = map_rect(screen);
        let factor = 1.2_f64.powf(-amount);
        let mut st = lock(&STATE);
        let dim = view_dim_of(&st);
        let anchor = if hit(area, point) {
            Some(point)
        } else {
            None
        };
        if let Some(cache) = st.caches.get_mut(&dim) {
            let anchor = if cache.follow { None } else { anchor };
            zoom_cache(cache, anchor, area, factor);
        }
    }
    event.cancelled = true;
    Flow::Cancel
}

pub(crate) fn key_pressed(host: &dyn ClientHost, event: &mut ScreenKeyPressedPreEvent<'_>) -> Flow {
    if !is_open(host) {
        return Flow::Continue;
    }
    if crate::radar::menu_open(){if event.key=="key.keyboard.escape"&&!event.repeat{crate::radar::close_menu();}event.cancelled=true;return Flow::Cancel;}
    let toggle=map_key(host,event.key);
    // Native screen repeats must never be interpreted as a new toggle.
    if (toggle||event.key=="key.keyboard.escape")&&(event.repeat||recent(host)){
        event.cancelled=true;return Flow::Cancel
    }
    if event.key=="key.keyboard.f1"{if !event.repeat&&view_ready(host){toggle_map_gui(host,1);}event.cancelled=true;return Flow::Cancel;}
    if gui_hidden()&&!hidden_key_allowed(event.key)&&!toggle{event.cancelled=true;return Flow::Cancel;}
    if crate::profiles::key(host,event.key,event.modifiers){event.cancelled=true;return Flow::Cancel;}
    if !view_ready(host){if event.key=="key.keyboard.escape"||toggle{request_close();}event.cancelled=true;return Flow::Cancel;}
    // 对话框：Esc 取消，别的交给输入框（Enter 提交、Backspace 删字、Ctrl+V 粘贴）。
    {
        let mut st = lock(&STATE);
        if let Some(j)=st.jump.as_mut(){
            if event.key=="key.keyboard.escape"{cancel_jump(&mut st,host);}
            else{
                let outcome=j.widgets.key_pressed(host,event.key,event.modifiers);
                match jump_outcome(j,outcome){
                  DialogAction::Save=>{drop(st);commit_jump(host);}
                  DialogAction::Cancel=>cancel_jump(&mut st,host),
                  DialogAction::Stay=>{}
                }
            }
            event.cancelled=true;return Flow::Cancel;
        }
        if let Some(dialog) = st.dialog.as_mut() {
            if event.key == "key.keyboard.escape" {
                dialog.widgets.set_focus(host,None);st.dialog = None;
                event.cancelled = true;
                return Flow::Cancel;
            }
            let outcome=dialog.widgets.key_pressed(host,event.key,event.modifiers);
            let action=match outcome{Outcome::Submitted(_)=>DialogAction::Save,Outcome::Pressed(id)=>dialog_button(dialog,id),_=>DialogAction::Stay};
            match action{
             DialogAction::Save=>{drop(st);commit_dialog(host);}
             DialogAction::Cancel=>{dialog.widgets.set_focus(host,None);st.dialog=None;}
             DialogAction::Stay=>{}
            }
            event.cancelled = true;
            return Flow::Cancel;
        }
    }
    if lock(&STATE).list_open {
        if let Some(ui)=lock(&PANEL_UI).as_mut(){
            if ui.widgets.focused().is_some(){
                if event.key=="key.keyboard.escape"||event.key=="key.keyboard.enter"{ui.widgets.set_focus(host,None);}
                else{let _=ui.widgets.key_pressed(host,event.key,event.modifiers);}
                event.cancelled=true;return Flow::Cancel;
            }
        }
    }
    let screen = *lock(&LAST_SCREEN);
    let mut handled = true;
    {
        let mut st = lock(&STATE);
        match event.key {
            "key.keyboard.escape" if st.chunk_armed||st.chunk_selection.is_some()||st.drag.as_ref().is_some_and(|d|d.chunk.is_some())=>{
                st.chunk_armed=false;st.chunk_selection=None;st.drag=None;
                if st.menu.as_ref().is_some_and(|m|m.chunk_range.is_some()){st.menu=None;}
            }
            key if key=="key.keyboard.escape"||toggle => {if toggle{OPEN_KEY_LATCH.store(true,Ordering::Relaxed);}request_close();},
            "key.keyboard.n" => {
                drop(st);
                if let Some(camera) = host.camera() {
                    let pos = [camera.position[0], camera.position[1], camera.position[2]];
                    open_dialog(host, pos, camera.dimension.clone());
                }
                event.cancelled = true;
                return Flow::Cancel;
            }
            "key.keyboard.delete" | "key.keyboard.k" => {
                let name = st.selected.clone();
                drop(st);
                if let Some(name) = name {
                    if waypoints::remove(host,&name).is_some(){lock(&STATE).selected=None;say("标点已删除");}else{say("标点未删除（原记录保留）");}
                }
                event.cancelled = true;
                return Flow::Cancel;
            }
            "key.keyboard.l" => {st.list_open=!st.list_open;if !st.list_open{panel_blur(host);}},
            "key.keyboard.h" => {
                st.show_waypoints = !st.show_waypoints;
                let text = if st.show_waypoints {
                    "标点显示：开"
                } else {
                    "标点显示：关（按 H 恢复）"
                };
                let clock = st.frames;
                st.notice = Some((text.to_string(), clock));
            }
            "key.keyboard.p" | "key.keyboard.home" => {
                drop(st);
                switch_tab(host, 0);
                say("已回到玩家");
                event.cancelled = true;
                return Flow::Cancel;
            }
            // 0.12.0：Xaero 风格快捷键。
            "key.keyboard.g" => st.grid = !st.grid,
            "key.keyboard.b" => {
                drop(st);
                cycle_color_mode();
                event.cancelled = true;
                return Flow::Cancel;
            }
            "key.keyboard.o" => {
                drop(st);
                toggle_slime();
                event.cancelled = true;
                return Flow::Cancel;
            }
            "key.keyboard.tab" => {
                drop(st);
                cycle_tab(host);
                event.cancelled = true;
                return Flow::Cancel;
            }
            "key.keyboard.c" => {
                drop(st);
                toggle_layer(host);
                event.cancelled = true;
                return Flow::Cancel;
            }
            "key.keyboard.y" => {
                drop(st);
                toggle_layer_auto(host);
                event.cancelled = true;
                return Flow::Cancel;
            }
            "key.keyboard.equal" | "key.keyboard.keypad.add" if !gui_hidden()&&(event.key=="key.keyboard.keypad.add"||(event.modifiers & 1 != 0))=>{
                let point=event.screen.mouse;let blocked=point[1]<34.||st.menu.is_some()||st.info.is_some()||st.chunk_armed||st.chunk_selection.is_some()||st.drag.is_some()||(st.list_open&&hit(panel_rect(screen),point))||(0..19).any(|i|hit(tool_rect(i),point));
                drop(st);
                if !blocked&&hit(map_rect(screen),point){open_menu(host,point);run_menu(host,13);}
                event.cancelled=true;return Flow::Cancel;
            }
            "key.keyboard.equal" | "key.keyboard.keypad.add" => {
                zoom_current(&mut st, screen, None, 0.8);
            }
            "key.keyboard.minus" | "key.keyboard.keypad.subtract" => {
                zoom_current(&mut st, screen, None, 1.25);
            }
            "key.keyboard.right.bracket" | "key.keyboard.page.up" => {
                drop(st);
                step_layer(8);
                event.cancelled = true;
                return Flow::Cancel;
            }
            "key.keyboard.left.bracket" | "key.keyboard.page.down" => {
                drop(st);
                step_layer(-8);
                event.cancelled = true;
                return Flow::Cancel;
            }
            "key.keyboard.w" | "key.keyboard.up" => pan_current(&mut st, 0.0, -64.0),
            "key.keyboard.s" | "key.keyboard.down" => pan_current(&mut st, 0.0, 64.0),
            "key.keyboard.a" | "key.keyboard.left" => pan_current(&mut st, -64.0, 0.0),
            "key.keyboard.d" | "key.keyboard.right" => pan_current(&mut st, 64.0, 0.0),
            _ => handled = false,
        }
    }
    if handled {
        event.cancelled = true;
        Flow::Cancel
    } else {
        Flow::Continue
    }
}

pub(crate) fn char_typed(host: &dyn ClientHost, event: &mut ScreenCharTypedPreEvent<'_>) -> Flow {
    if !is_open(host) {
        return Flow::Continue;
    }
    if gui_hidden(){event.cancelled=true;return Flow::Cancel;}
    if crate::radar::menu_open(){event.cancelled=true;return Flow::Cancel;}
    if crate::profiles::char_typed(host,event.c){event.cancelled=true;return Flow::Cancel;}
    if !view_ready(host){event.cancelled=true;return Flow::Cancel;}
    let mut st = lock(&STATE);
    let outcome=if let Some(j)=st.jump.as_mut(){j.widgets.char_typed(host,event.c)}
    else if let Some(dialog)=st.dialog.as_mut(){dialog.widgets.char_typed(host,event.c)}
    else if st.list_open{drop(st);if let Some(ui)=lock(&PANEL_UI).as_mut(){ui.widgets.char_typed(host,event.c)}else{return Flow::Continue}}
    else{return Flow::Continue};
    if outcome.handled() {
        event.cancelled = true;
        Flow::Cancel
    } else {
        Flow::Continue
    }
}

/// Live-only snapshot scoped to the actual current dimension.
pub(crate) fn markers(host:&dyn ClientHost,dim:&str)->Vec<Marker>{
    let st=lock(&STATE);
    if st.marker_dim!=dim||host.millis().saturating_sub(st.marker_at)>=1500{return Vec::new()}
    st.markers.clone()
}

// ── 色表与明暗 ───────────────────────────────────────────────────

/// 原版地图色：`BlockState::map_color` 给的是这张表的编号。
fn palette(index: u8) -> u32 {
    const MAP_COLORS: [u32; 62] = [
        0, 8368696, 16247203, 13092807, 16711680, 10526975, 10987431, 31744, 16777215, 10791096,
        9923917, 7368816, 4210943, 9402184, 16776437, 14188339, 11685080, 6724056, 15066419,
        8375321, 15892389, 5000268, 10066329, 5013401, 8339378, 3361970, 6704179, 6717235, 10040115,
        1644825, 16445005, 6085589, 4882687, 55610, 8476209, 7340544, 13742497, 10441252, 9787244,
        7367818, 12223780, 6780213, 10505550, 3746083, 8874850, 5725276, 8014168, 4996700, 4993571,
        5001770, 9321518, 2430480, 12398641, 9715553, 6035741, 1474182, 3837580, 5647422, 1356933,
        6579300, 14200723, 8365974,
    ];
    MAP_COLORS.get(index as usize).copied().unwrap_or(0)
}

pub(crate) fn shade_color(rgb: u32, shade: f32) -> u32 {
    let r = (((rgb >> 16) & 0xFF) as f32 * shade) as u32;
    let g = (((rgb >> 8) & 0xFF) as f32 * shade) as u32;
    let b = ((rgb & 0xFF) as f32 * shade) as u32;
    0xFF00_0000 | (r << 16) | (g << 8) | b
}

// Map archive: files are isolated by save/server, dimension, sampling layer
// and signed 64×64 grid region. Only already received chunks are read.
fn tile_of(k:(i32,i32))->(i32,i32){(k.0.div_euclid(TILE_EDGE),k.1.div_euclid(TILE_EDGE))}
fn tile_name(world:&str,dim:&str,key:LevelKey,tile:(i32,i32))->String{
 format!("maptile_{:016x}_{:016x}_{}_{}_{}_{}_{}.bin",fnv1a(world.as_bytes()),fnv1a(dim.as_bytes()),key.0,key.1,key.2,tile.0,tile.1)
}
fn tile_encode(c:&HashMap<(i32,i32),Cell>,tile:(i32,i32))->Vec<u8>{
 let mut out=TILE_MAGIC.to_vec();out.extend_from_slice(&0u32.to_le_bytes());let mut n=0u32;
 for z in 0..TILE_EDGE{for x in 0..TILE_EDGE{
  let k=(tile.0*TILE_EDGE+x,tile.1*TILE_EDGE+z);
  let Some(cell)=c.get(&k).filter(|c|c.recorded())else{continue};
  out.extend_from_slice(&((z*TILE_EDGE+x)as u16).to_le_bytes());
  for v in [cell.y as u32,cell.top as u32,cell.color,cell.biome]{out.extend_from_slice(&v.to_le_bytes());}
  out.push(cell.disk_sky());out.push(cell.block_light.min(15));n+=1;
 }}
 out[8..12].copy_from_slice(&n.to_le_bytes());out
}
fn tile_decode(bytes:&[u8],tile:(i32,i32))->Option<HashMap<(i32,i32),Cell>>{
 if bytes.get(..8)!=Some(&TILE_MAGIC[..])||bytes.len()<12{return None}
 let n=u32::from_le_bytes(bytes[8..12].try_into().ok()?)as usize;
 if n>TILE_CELLS||bytes.len()!=12+n*20{return None}
 let mut cells=HashMap::with_capacity(n);
 for row in bytes[12..].chunks_exact(20){
  let i=u16::from_le_bytes(row[..2].try_into().ok()?)as i32;if i>=TILE_EDGE*TILE_EDGE{return None}
  let k=(tile.0.checked_mul(TILE_EDGE)?.checked_add(i%TILE_EDGE)?,tile.1.checked_mul(TILE_EDGE)?.checked_add(i/TILE_EDGE)?);
  let u=|i:usize|u32::from_le_bytes(row[i..i+4].try_into().unwrap());
  let mut c=Cell{y:u(2)as i32,top:u(6)as i32,color:u(10),shaded:0,biome:u(14),block_light:row[19].min(15),..Cell::default()};c.decode_sky(row[18],true);
  if k.0.abs_diff(0)>30_001_000||k.1.abs_diff(0)>30_001_000||c.y.abs_diff(0)>100_000||c.top.abs_diff(0)>100_000{return None}
  if c.recorded()&&cells.insert(k,c).is_some(){return None}
 }Some(cells)
}
fn read_tile_files(files:&dyn ConfigFiles,world:&str,dim:&str,key:LevelKey,tile:(i32,i32))->Result<HashMap<(i32,i32),Cell>,String>{
 match optional_file(files,&tile_name(world,dim,key,tile))?{
    None=>Ok(HashMap::new()),Some(bytes)=>tile_decode(&bytes,tile).ok_or_else(||"地图分区损坏".to_string())
 }
}
fn merge_tile_cell(cells:&mut HashMap<(i32,i32),Cell>,k:(i32,i32),cell:Cell,legacy:bool){
 if legacy{cells.entry(k).or_insert(cell);}else{cells.insert(k,cell);}
}
fn write_tile(files:&dyn ConfigFiles,world:&str,dim:&str,key:LevelKey,tile:(i32,i32),level:&Level)->Option<HashMap<(i32,i32),Cell>>{
 let path=ConfigPath::new(&tile_name(world,dim,key,tile)).ok()?;
 // It is unsafe to equate a corrupt/unreadable file with an unexplored region.
 let mut merged=read_tile_files(files,world,dim,key,tile).ok()?;
 // Only pending observations are writes. Clean resident pixels never overwrite
 // newer observations already recorded by the archive.
 for z in 0..TILE_EDGE{for x in 0..TILE_EDGE{
  let k=(tile.0*TILE_EDGE+x,tile.1*TILE_EDGE+z);
  if !level.dirty_cells.contains(&k){continue}
  let c=level.cells.get(&k).filter(|c|c.recorded())?;
  merge_tile_cell(&mut merged,k,*c,level.legacy_cells.contains(&k));
 }}
 files.write(&path,&tile_encode(&merged,tile)).ok()?;
 Some(merged)
}
fn acknowledge_tile(level:&mut Level,key:LevelKey,tile:(i32,i32),saved:&HashMap<(i32,i32),Cell>){
 level.dirty_tiles.remove(&tile);
 for z in 0..TILE_EDGE{for x in 0..TILE_EDGE{
  let k=(tile.0*TILE_EDGE+x,tile.1*TILE_EDGE+z);
  // In a migrated overlap the on-disk tile won. Replace the old preview in RAM
  // too, rather than clearing the legacy marker and showing a stale color.
  if level.legacy_cells.contains(&k){if let Some(c)=saved.get(&k){insert_cell_inner(level,key,k,*c,false);}}
  level.dirty_cells.remove(&k);level.legacy_cells.remove(&k);
 }}
}
fn flush_tiles(host:&dyn ClientHost,world:&str,max:usize){
 let start=host.millis();let mut st=lock(&STATE);
 if st.world_key!=world||st.storage_blocked{return}
 // Rotate to avoid a single failed region starving unrelated regions. Do not
 // hold a list of all pixel data or attempt more than the normal frame budget.
 let mut tried=0;let mut failed=false;
 for i in 0..max{
  if tried>0&&host.millis().saturating_sub(start)>=8{break}
  let len:usize=st.caches.values().flat_map(|c|c.levels.values()).map(|l|l.dirty_tiles.len()).sum();
  if len==0{break}
  let index=st.flush_cursor.wrapping_add(i)%len;
  let Some((dim,key,tile))=st.caches.iter().flat_map(|(d,c)|c.levels.iter().map(move |(&k,l)|(d,k,l))).scan(index,|skip,(d,k,l)|{
    if *skip>=l.dirty_tiles.len(){*skip-=l.dirty_tiles.len();Some(None)}else{let t=l.dirty_tiles.iter().nth(*skip).copied();Some(t.map(|t|(d.clone(),k,t)))}
  }).flatten().next()else{break};tried+=1;
  if let Some(level)=st.caches.get_mut(&dim).and_then(|c|c.levels.get_mut(&key)){
   if let Some(saved)=write_tile(host.data_files(),world,&dim,key,tile,level){acknowledge_tile(level,key,tile,&saved);}else{failed=true;}
  }
 }
 st.flush_cursor=st.flush_cursor.wrapping_add(tried);
 st.save_error=failed;
}
fn can_open_layer(cache:&DimCache,key:LevelKey)->bool{
 cache.levels.contains_key(&key)||cache.levels.len()<MAX_LEVELS+4||cache.levels.values().any(|v|v.dirty_tiles.is_empty())
}
fn trim_tiles(level:&mut Level,gx:i32,gz:i32){
 let center=tile_of((gx,gz));let counts=level.cells.tile_counts();
 let mut candidates:Vec<_>=counts.into_iter().filter(|(t,_)|!level.dirty_tiles.contains(t)).collect();
 candidates.sort_unstable_by_key(|(t,_)|std::cmp::Reverse((t.0 as i64-center.0 as i64).pow(2)+(t.1 as i64-center.1 as i64).pow(2)));
 let mut remove=HashSet::new();let mut keep=level.cells.len();
 for(t,n)in candidates{if keep<=MAX_CELLS_PER_LEVEL*3/4{break}remove.insert(t);keep=keep.saturating_sub(n);}
 if remove.is_empty(){return}
 evict_clean_regions(level,&remove);
}
fn evict_clean_regions(level:&mut Level,remove:&HashSet<(i32,i32)>){
 let old=level.cells.len();
 level.cells.evict_tiles(remove,&level.dirty_tiles);
 level.legacy_cells.retain(|&k|!remove.contains(&tile_of(k))||level.dirty_tiles.contains(&tile_of(k)));
 level.disk_seen.retain(|t|!remove.contains(t)||level.dirty_tiles.contains(t));
 let evicted:HashSet<_>=remove.iter().copied().filter(|t|!level.dirty_tiles.contains(t)).collect();
 level.background.forget_tiles(&evicted);
 level.chunk_counts.retain(|c,_|!evicted.contains(&(c.0.div_euclid(TILE_EDGE/16),c.1.div_euclid(TILE_EDGE/16))));
 if level.cells.len()!=old{level.revision=level.revision.wrapping_add(1);level.pending.clear();level.cursor=0;level.built_cols=-1;}
}
fn region_distance(a:(i32,i32),b:(i32,i32))->i128{
 let dx=i128::from(a.0)-i128::from(b.0);let dz=i128::from(a.1)-i128::from(b.1);dx*dx+dz*dz
}
fn make_room_for_tile(level:&mut Level,incoming:(i32,i32),center:(i32,i32),need:usize)->bool{
 let overflow=level.cells.len().saturating_add(need).saturating_sub(MAX_CELLS_PER_LEVEL);
 if overflow==0{return true}
 let incoming_distance=region_distance(incoming,center);
 let mut candidates:Vec<_>=level.cells.tile_counts().into_iter().filter(|(t,_)|
    *t!=incoming&&!level.dirty_tiles.contains(t)&&region_distance(*t,center)>incoming_distance).collect();
 candidates.sort_unstable_by_key(|(t,_)|std::cmp::Reverse((region_distance(*t,center),*t)));
 let mut freed=0;let mut remove=HashSet::new();
 for(t,n)in candidates{freed+=n;remove.insert(t);if freed>=overflow{break}}
 // No mutation if nearby data or unflushed observations are the only space.
 if freed<overflow{return false}
 evict_clean_regions(level,&remove);true
}
fn defer_disk_tile(level:&mut Level,tile:(i32,i32),now:u64){
 const CAP:usize=512;
 if level.disk_retry.len()>=CAP&&!level.disk_retry.contains_key(&tile){
  if let Some(old)=level.disk_retry.iter().min_by_key(|(_,v)|**v).map(|(t,_)|*t){level.disk_retry.remove(&old);}
 }
 level.disk_retry.insert(tile,now.saturating_add(2000));
}
fn restore_quantum(q:i32,frame:u64)->i32{
 if frame%3!=0{return q}
 let candidates=[1,4,16];
 let mut available=candidates.into_iter().filter(|n|*n!=q);
 let count=if candidates.contains(&q){2}else{3};
 available.nth(((frame/3)%count)as usize).unwrap_or(q)
}
#[test]fn archive_restore_can_read_other_background_resolutions_when_zoomed_in(){
 assert_eq!([0,1,2,3,4,5].map(|f|restore_quantum(1,f)),[4,1,1,16,1,1]);
 assert_eq!([0,3,6,9].map(|f|restore_quantum(7,f)),[1,4,16,1]);
 assert_eq!([0,3].map(|f|restore_quantum(16,f)),[1,4]);
}
fn disk_tile_ready(level:&Level,tile:(i32,i32),now:u64)->bool{
 !level.disk_seen.contains(&tile)&&level.disk_retry.get(&tile).is_none_or(|&until|now>=until)
}
#[allow(clippy::too_many_arguments)]
fn restore_view(host:&dyn ClientHost,world:&str,dim:&str,cache:&mut DimCache,key:LevelKey,cx:f64,cz:f64,step:f64,cols:i32,rows:i32,frame:u64,budget:usize)->bool{
 if world.is_empty()||!can_open_layer(cache,key){return false}
 let q=key.0.max(1);let center=tile_of((grid(cx,q),grid(cz,q)));
 let a=tile_of((grid(cx-cols as f64*step/2.,q),grid(cz-rows as f64*step/2.,q)));
 let b=tile_of((grid(cx+cols as f64*step/2.,q),grid(cz+rows as f64*step/2.,q)));
 let level=cache.level_mut(key,frame);
 if level.cells.len()>MAX_CELLS_PER_LEVEL{trim_tiles(level,grid(cx,q),grid(cz,q));return true}
 let now=host.millis();
 level.disk_retry.retain(|_,until|*until>now);
 level.disk_waiting.retain(|t|(t.0-center.0).abs()<=16&&(t.1-center.1).abs()<=16);
 if level.disk_seen.len()>2048{level.disk_seen.retain(|t|(t.0-center.0).abs()<16&&(t.1-center.1).abs()<16);}
 if budget==0{return false}
 let mut nearest=None;
 for z in a.1.max(center.1-16)..=b.1.min(center.1+16){for x in a.0.max(center.0-16)..=b.0.min(center.0+16){
    let tile=(x,z);
    if !disk_tile_ready(level,tile,now){continue}
    let candidate=(region_distance(tile,center),tile);
    if nearest.is_none_or(|old|candidate<old){nearest=Some(candidate);}
 }}
 if let Some((_,tile))=nearest{
    restore_region(host.data_files(),world,dim,key,level,tile,center,now);true
 }else{false}
}
// Read at most once while the region is resident, including a confirmed
// absent region. A failed read never grants permission to resample/overwrite.
fn restore_region(files:&dyn ConfigFiles,world:&str,dim:&str,key:LevelKey,level:&mut Level,tile:(i32,i32),center:(i32,i32),now:u64)->bool{
 if level.disk_seen.contains(&tile){return true}
 let Ok(data)=read_tile_files(files,world,dim,key,tile)else{defer_disk_tile(level,tile,now);return false};
 let need=data.keys().filter(|k|!level.cells.contains_key(k)).count();
 if !make_room_for_tile(level,tile,center,need){defer_disk_tile(level,tile,now);return false}
 level.disk_seen.insert(tile);
 for(k,c)in data{if !recorded_sample(level,k)||level.legacy_cells.contains(&k){insert_cell_inner(level,key,k,c,false);}}
 // Pending acquisition already checks live residency. Loading a region
 // does NOT invalidate and rebuild a full-screen queue. Only recovering a
 // region skipped due to a prior disk error needs a new acquisition pass.
 if level.disk_waiting.remove(&tile){level.built_cols=-1;}
 true
}
// Grow only after a full cheap batch; reduce promptly if host calls are
// expensive. One batch / one visited chunk per acquisition tick remains.
fn next_background_batch(current:usize,elapsed:u64,cave:bool)->usize{
    let ceiling=if cave{32}else{64};
    if elapsed>=4{(current/2).max(4)}
    else if elapsed<=1{(current+4).min(ceiling)}
    else{current.min(ceiling)}
}
#[test]fn adaptive_batch_remains_small_and_backs_off(){
    assert_eq!(next_background_batch(16,0,false),20);
    assert_eq!(next_background_batch(64,0,false),64);
    assert_eq!(next_background_batch(32,0,true),32);
    assert_eq!(next_background_batch(32,9,true),16);
    assert_eq!(next_background_batch(4,100,true),4);
}
// Incremental background acquisition. Disk restore, retry/repair and native
// sampling are distinct tasks, not a single burst of work on a game tick.
fn background_acquire(host:&dyn ClientHost,world:&LevelRef,world_key:&str,dim:&str,level:&mut Level,
    key:LevelKey,band:Option<i32>,center_tile:(i32,i32)){
    if host.hook_budget_remaining().is_some_and(|ms|ms<15){return}
    let Some((chunk,mut next))=level.background.pending.pop_front()else{return};
    if complete_chunk(level,chunk){return}
    let tile=tile_of((chunk.0*16,chunk.1*16));
    if !level.disk_seen.contains(&tile){
        let restored=disk_tile_ready(level,tile,host.millis())
            &&restore_region(host.data_files(),world_key,dim,key,level,tile,center_tile,host.millis());
        // Restore and native sampling remain separate ticks. A failed
        // disk read must not block the rest of the visited-chunk queue.
        if !complete_chunk(level,chunk){
            if restored{level.background.pending.push_front((chunk,next));}
            else{level.background.pending.push_back((chunk,next));}
        }
        return
    }
    let cave=key.1!=0||band.is_some();
    let budget=if level.background.batch==0{
        if cave{BACKGROUND_CAVE_COLUMNS}else{BACKGROUND_COLUMNS}
    }else{level.background.batch.min(if cave{32}else{64})};
    let started=host.millis();
    let mut ask=Vec::with_capacity(budget);
    // At most 256 cheap cache checks and exactly one small native batch.
    while next<256&&ask.len()<budget{
        let k=(chunk.0*16+(next%16)as i32,chunk.1*16+(next/16)as i32);
        next+=1;
        if !recorded_sample(level,k){ask.push(k);}
    }
    if !ask.is_empty(){
        probe_host(level,host,world,key,&ask,band);
        if ask.len()==budget{
            level.background.batch=next_background_batch(budget,host.millis().saturating_sub(started),cave);
        }
    }
    // Retry failed columns on the next pass, skipping successful samples.
    // Rotate unfinished chunks rather than starving newly visited chunks.
    level.clear_missing();
    let complete=complete_chunk(level,chunk);
    level.background.finish_batch(chunk,next,complete);
}
fn background_map(host:&dyn ClientHost,frame:u64,explore:bool,refresh:bool){
 if !explore&&!refresh{return}
 let Some(p)=host.local_player()else{return};let Some(world)=p.level(host)else{return};
 let Some(dim)=world.dimension().id(host)else{return};if dim!=crate::profiles::recording_dim(host){return}let Some(pos)=p.entity().position(host)else{return};
 if pos.iter().any(|x|!x.is_finite()){return}
 let mut st=lock(&STATE);if st.world_key.is_empty(){return}
 // Periodic persist_tick already trims global caches. Avoid duplicate passes
 // on every acquisition tick; pause if the existing memory limit is exceeded.
 if cell_count(&st)>MAX_RAM_CELLS||dirty_pixels(&st.caches)>=BACKPRESSURE_CELLS{return}
 let world_key=st.world_key.clone();st.current=dim.clone();
 if !st.dims.contains(&dim){st.dims.push(dim.clone());}
 // Terrain changes already track dirty pixels. Only mark metadata dirty
 // when a persisted view actually changes, avoiding idle checkpoints.
 let metadata_changed=st.caches.get(&dim).is_none_or(|c|{
    let mut observed=c.cave;observed.observe(Some(pos[1]));!c.seeded||observed!=c.cave
 });
 st.dirty|=metadata_changed;
 let cache=st.caches.entry(dim.clone()).or_insert_with(||DimCache::for_dim(&dim));
 if !cache.seeded{cache.center_x=pos[0];cache.center_z=pos[2];cache.seeded=true;}
 cache.cave.observe(Some(pos[1]));
 let key=cache.cave.key(1);
 if !can_open_layer(cache,key){return}
 let cave=roofed(&dim)&&cache.cave.mode==0;
 let band=if cave{Some(pos[1].floor()as i32)}else{None};
 let center=((pos[0].floor()as i32).div_euclid(16),(pos[2].floor()as i32).div_euclid(16));
 // A finished resident chunk with no backlog needs no native work.
 if explore&&!refresh&&cache.levels.get(&key).is_some_and(|l|
    l.cells.len()<=MAX_CELLS_PER_LEVEL&&complete_chunk(l,center)&&l.background.pending.is_empty()){return}
 let radius=render_chunk_radius(host.graphics_options().render_distance);
 let here=[pos[0].floor()as i32,pos[1].floor()as i32,pos[2].floor()as i32];
 let target={
    let level=cache.level_mut(key,frame);
    if let Some(b)=band{if level.shift_band(b){level.background=BackgroundQueue::default();}}
    level.background.retain_near(center,radius);
    if explore{
        let done=complete_chunk(level,center);
        level.background.visit(center,done);
    }
    // Drop completed tasks (including chunks completed by disk restore).
    let counts=&level.chunk_counts;
    level.background.pending.retain(|(c,_)|counts.get(c)!=Some(&256));
    level.background.pending.front().map(|(c,_)|*c)
 };
 // Only test the selected chunk, never query terrain in all surrounding
 // chunks. Fall back to the resident journal on older host implementations.
 let target_loaded=target.is_some_and(|c|{
    let at=if c==center{here}else{[c.0*16+8,here[1],c.1*16+8]};
    if world.is_loaded(host,at){true}else{
        cache.roster.update(host,&world,host.millis());
        cache.roster.loaded.as_ref().is_none_or(|loaded|loaded.contains(&c))
    }
 });
 let center_loaded=refresh&&if target==Some(center){target_loaded}else if world.is_loaded(host,here){true}else{
    cache.roster.update(host,&world,host.millis());
    cache.roster.loaded.as_ref().is_none_or(|loaded|loaded.contains(&center))
 };
 let level=cache.level_mut(key,frame);
 // An actually unloaded chunk's recorded pixels remain in the archive.
 // Re-entering it starts a new pass that skips all previously saved pixels.
 if target.is_some()&&!target_loaded{level.background.pending.pop_front();}
 let center_tile=tile_of((center.0*16,center.1*16));
 let now=host.millis();
 level.disk_retry.retain(|_,until|*until>now);
 level.disk_waiting.retain(|t|(t.0-center_tile.0).abs()<=16&&(t.1-center_tile.1).abs()<=16);
 if level.disk_seen.len()>2048{level.disk_seen.retain(|t|(t.0-center_tile.0).abs()<16&&(t.1-center_tile.1).abs()<16);}
 // Eviction is its own task; do not add a native query on the same tick.
 if level.cells.len()>MAX_CELLS_PER_LEVEL{
    trim_tiles(level,grid(pos[0],1),grid(pos[2],1));return
 }
 // A refresh-only configuration never acquires unknown pixels. Restore
 // only the historical tile containing the player's current chunk.
 if refresh&&!explore&&!level.disk_seen.contains(&center_tile){
    if disk_tile_ready(level,center_tile,now){
        restore_region(host.data_files(),&world_key,&dim,key,level,center_tile,center_tile,now);
    }
    return
 }
 if refresh&&center_loaded&&host.hook_budget_remaining().is_none_or(|ms|ms>=15){
    let gx=grid(pos[0],1);let gz=grid(pos[2],1);let n=(frame/20)as i32;
    let cells:Vec<_>=(0..if key.1!=0||cave{8}else{16}).map(|i|{let k=n.wrapping_mul(16).wrapping_add(i);(gx+k.rem_euclid(17)-8,gz+(k/17).rem_euclid(17)-8)})
        .filter(|&k|recorded_sample(level,k)&&(k.0.div_euclid(16),k.1.div_euclid(16))==center&&level.disk_seen.contains(&tile_of(k))).collect();
    if !cells.is_empty(){probe_host(level,host,&world,key,&cells,band);return}
 }
 if explore&&target_loaded{
    background_acquire(host,&world,&world_key,&dim,level,key,band,center_tile);
 }
}
#[test]fn background_queue_preserves_departed_progress_and_only_queues_actual_visits(){
 let mut q=BackgroundQueue::default();
 let a=(0,0);let b=(1,0);
 q.visit(a,false);assert_eq!(q.pending.pop_front(),Some((a,0)));
 q.finish_batch(a,16,false);
 q.retain_near(b,4);q.visit(b,false);
 assert_eq!(q.pending.pop_front(),Some((b,0)));
 q.finish_batch(b,16,false);
 assert_eq!(q.pending.pop_front(),Some((a,16)));
 q.finish_batch(a,256,false); // missing samples need another pass
 assert_eq!(q.pending.pop_front(),Some((b,16)));
 q.finish_batch(b,256,true);
 assert_eq!(q.pending.pop_front(),Some((a,0)));
 assert!(q.pending.is_empty());
}
#[test]fn background_queue_unload_eviction_and_revisit_preserve_negative_chunk_coordinates(){
 let mut q=BackgroundQueue::default();let c=(-1,-5);
 q.visit(c,false);q.visit(c,false);assert_eq!(q.pending.len(),1);
 q.retain_near((0,0),4);assert!(q.pending.is_empty());
 q.visit(c,false);q.forget_tiles(&HashSet::from([(-1,-2)]));
 assert!(q.pending.is_empty());q.visit(c,false);
 assert_eq!(q.pending.pop_front(),Some((c,0)));
 q.visit(c,true);assert!(q.pending.is_empty());
}
#[test]fn background_disk_schedule_separates_io_from_sampling(){
 for t in 1..100{if t%2==0{assert!(!flush_due(t,false,false));assert!(!flush_due(t,false,true));}
 assert!(flush_due(t,true,false));}
 assert_eq!((1..=20).filter(|&t|flush_due(t,false,false)).count(),1);
}
#[test]fn map_tiles_are_world_dimension_and_layer_isolated(){
 assert_eq!(tile_of((-1,-64)),(-1,-1));assert_eq!(tile_of((-65,63)),(-2,0));
 let a=tile_name("world-a","minecraft:overworld",(1,0,0),(-2,0));
 assert_ne!(a,tile_name("world-b","minecraft:overworld",(1,0,0),(-2,0)));
 assert_ne!(a,tile_name("world-a","minecraft:the_end",(1,0,0),(-2,0)));
 assert_ne!(a,tile_name("world-a","minecraft:overworld",(1,1,0),(-2,0)));
 let mut cells=HashMap::new();cells.insert((-65,63),Cell{y:80,top:82,color:0xff102030,shaded:0,biome:4,sky_light:15,block_light:7,confirmed_empty:false});
 cells.insert((-64,63),Cell{color:1,..Cell::default()});
 let data=tile_encode(&cells,(-2,0));let decoded=tile_decode(&data,(-2,0)).unwrap();
 assert_eq!(decoded.len(),1);assert_eq!(decoded[&(-65,63)].color,0xff102030);assert_eq!(decoded[&(-65,63)].block_light,7);
 assert!(tile_decode(&data[..data.len()-1],(-2,0)).is_none());
}

#[test] fn legacy_tiles_never_replace_newer_disk_pixels(){
 let k=(2,3);let mut saved=HashMap::new();let current=Cell{color:99,..Cell::default()};let old=Cell{color:1,..Cell::default()};
 saved.insert(k,current);merge_tile_cell(&mut saved,k,old,true);assert_eq!(saved[&k].color,99);
 merge_tile_cell(&mut saved,k,old,false);assert_eq!(saved[&k].color,1);
 merge_tile_cell(&mut saved,(0,0),current,true);assert_eq!(saved[&(0,0)].color,99);
}
#[test]fn historical_region_load_at_limit_evicts_far_clean_not_unsaved(){
 let mut l=Level::new();let key=(1,0,0);
 for t in 0..43{for z in 0..TILE_EDGE{for x in 0..TILE_EDGE{
   l.cells.insert((t*TILE_EDGE+x,z),Cell{color:1,..Cell::default()});
 }}l.disk_seen.insert((t,0));}
 assert!(l.cells.len()+TILE_CELLS>MAX_CELLS_PER_LEVEL);
 l.dirty_tiles.insert((0,0));l.dirty_cells.insert((0,0));
 let prior=l.revision;
 assert!(make_room_for_tile(&mut l,(50,0),(50,0),TILE_CELLS));
 assert!(l.cells.contains_key(&(0,0)));assert!(!l.cells.contains_key(&(TILE_EDGE,0)));assert!(!l.disk_seen.contains(&(1,0)));
 assert!(l.revision>prior);assert!(l.cells.len()+TILE_CELLS<=MAX_CELLS_PER_LEVEL);
 for z in 0..TILE_EDGE{for x in 0..TILE_EDGE{insert_cell_inner(&mut l,key,(50*TILE_EDGE+x,z),Cell{color:0xff112233,..Cell::default()},false);}}
 assert_eq!(l.cells.len(),43*TILE_CELLS);assert!(l.cells.contains_key(&(50*TILE_EDGE,0)));
 let count=l.cells.len();let rev=l.revision;
 assert!(!make_room_for_tile(&mut l,(-100,0),(50,0),TILE_CELLS));assert_eq!(l.cells.len(),count);assert_eq!(l.revision,rev);
}
#[test]fn corrupt_region_retry_does_not_starve_neighbors_and_has_cap(){
 let mut l=Level::new();defer_disk_tile(&mut l,(0,0),1000);
 assert!(!disk_tile_ready(&l,(0,0),1001));assert!(disk_tile_ready(&l,(1,0),1001));assert!(disk_tile_ready(&l,(0,0),3000));
 for i in 0..600{defer_disk_tile(&mut l,(i,1),2000);}
 assert!(l.disk_retry.len()<=512);
 let mut tile=HashMap::new();tile.insert((1,1),Cell{color:1,y:i32::MAX,..Cell::default()});
 assert!(tile_decode(&tile_encode(&tile,(0,0)),(0,0)).is_none());
}
#[test]fn same_cell_count_refresh_changes_terrain_revision_and_drag_direction(){
 let mut l=Level::new();let k=(1,0,0);
 let a=Cell{color:0xff112233,y:50,top:50,..Cell::default()};
 insert_cell_inner(&mut l,k,(0,0),a,false);let before=l.revision;
 insert_cell_inner(&mut l,k,(0,0),a,false);assert_eq!(l.revision,before);
 insert_cell_inner(&mut l,k,(0,0),Cell{color:0xff334455,..a},false);
 assert_eq!(l.cells.len(),1);assert!(l.revision>before);
 assert_ne!(l.generation,Level::new().generation);
 assert_eq!(terrain_translation([12.,-6.],[0.,0.],2.),[-6,3]);
}
#[test] fn dirty_layers_and_regions_cannot_be_evicted_before_write(){
 let mut l=Level::new();for tile in 0..48 {for z in 0..TILE_EDGE{for x in 0..TILE_EDGE{
  l.cells.insert((tile*TILE_EDGE+x,z),Cell{color:1,..Cell::default()});
 }}}
 l.dirty_tiles.insert((47,0));trim_tiles(&mut l,0,0);
 assert!(l.cells.contains_key(&(47*TILE_EDGE,0)));assert!(l.cells.contains_key(&(0,0)));
 assert!(l.cells.len()<=MAX_CELLS_PER_LEVEL);
 let mut c=DimCache::new();for i in 1..=(MAX_LEVELS+4){let mut l=Level::new();l.dirty_tiles.insert((1,2));c.levels.insert((i as i32,0,0),l);}
 assert!(!can_open_layer(&c,(100,0,0)));assert!(can_open_layer(&c,(1,0,0)));
}

#[test]fn waypoint_panel_filter_controls_stay_inside_sidebar(){
 for screen in [[320.,180.],[480.,270.],[854.,480.],[1920.,1080.]]{
  let [x,y,w,h]=panel_rect(screen);let r=panel_nav_rects(screen);
  for a in r{assert!(a[0]>=x && a[1]>=y && a[0]+a[2]<=x+w && a[1]+a[3]<=y+h);}
  for pair in r.windows(2){assert!(pair[0][0]+pair[0][2]<=pair[1][0]);}
 }
}

#[test]fn waypoint_search_supports_names_dimensions_and_positions(){
 let p=waypoints::Waypoint{name:"Home 主基地".into(),pos:[-35.,64.,120.],color:0xff00ff00,dim:"minecraft:overworld".into(),icon:4,disabled:false,temporary:false,auto_death:false};
 for q in ["","home","HOME","主基地","主世界","overworld","-35","64 120"]{assert!(waypoint_matches(&p,q),"{q}");}
 assert!(!waypoint_matches(&p,"不存在的标点"));
 let mut p=p;p.name="Home Base".into();assert!(waypoint_matches(&p,"hb"));
 assert!(panel_point_matches(&p,"HB",false));p.disabled=true;assert!(!panel_point_matches(&p,"HB",false));assert!(panel_point_matches(&p,"HB",true));
}

#[test]fn similar_long_save_names_do_not_share_terrain_cache(){
 let a="sp_example_test_world_shared_prefix_001_aabbccdd";
 let b="sp_example_test_world_shared_prefix_002_11223344";
 assert_ne!(cache_file_name(a),cache_file_name(b));
 assert!(safe_legacy_cache_name(a).is_none()&&safe_legacy_cache_name(b).is_none());
 assert_eq!(safe_legacy_cache_name("mp_0123456789abcdef").as_deref(),Some("mapcache_mp_0123456789abcdef.bin"));
 assert_ne!(tile_name(a,"minecraft:overworld",(1,0,0),(0,0)),tile_name(b,"minecraft:overworld",(1,0,0),(0,0)));
}

fn cell_count(st:&Maps)->usize{st.caches.values().flat_map(|c|c.levels.values()).map(|l|l.cells.len()).sum()}
fn trim_global(st:&mut Maps){
 let mut total=cell_count(st);if total<=MAX_RAM_CELLS{return}
 let view_dim=view_dim_of(st);
 let mut candidates=Vec::new();
 for(dim,cache)in &st.caches{for(&key,level)in &cache.levels{
  if !level.dirty_tiles.is_empty(){continue}
  let visible=dim==&view_dim&&key==cache.cave.key(cache.q);
  if !visible{candidates.push((dim==&view_dim||dim==&st.current,level.used,dim.clone(),key,level.cells.len()));}
 }}
 candidates.sort_unstable_by_key(|v|(v.0,v.1));
 for(_,_,dim,key,count)in candidates{
  if total<=MAX_RAM_CELLS*3/4{break}
  if let Some(cache)=st.caches.get_mut(&dim){cache.levels.remove(&key);total=total.saturating_sub(count);}
 }
}

#[cfg(test)]
mod archive_transaction_tests {
 use super::*;
 use std::cell::{Cell as Flag, RefCell};
 use mod_api::{ConfigEntry,ConfigStat};
 #[derive(Default)]
 struct Files { data: RefCell<HashMap<String,Vec<u8>>>, fail_read:Flag<bool>, fail_write:Flag<bool> }
 impl ConfigFiles for Files {
  fn read(&self,p:&ConfigPath)->Result<Vec<u8>,ConfigFileError>{if self.fail_read.get(){return Err(ConfigFileError::Io("read failure".into()))}self.data.borrow().get(&String::from(p)).cloned().ok_or(ConfigFileError::NotFound)}
  fn write(&self,p:&ConfigPath,b:&[u8])->Result<(),ConfigFileError>{if self.fail_write.get(){return Err(ConfigFileError::Io("disk full".into()))}self.data.borrow_mut().insert(String::from(p),b.to_vec());Ok(())}
  fn list(&self,_:&ConfigPath,_:Option<&str>,_:u32)->Result<Vec<ConfigEntry>,ConfigFileError>{Ok(vec![])}
  fn stat(&self,_:&ConfigPath)->Result<Option<ConfigStat>,ConfigFileError>{Ok(None)}
  fn delete(&self,_:&ConfigPath)->Result<(),ConfigFileError>{panic!("archive must not delete user files")}
 }
 #[test] fn persisted_region_wins_before_new_acquisition_without_repacking(){
  let files=Files::default();let key=(1,0,0);let tile=(0,0);
  let mut disk=HashMap::new();disk.insert((1,1),c(0xff123456));
  files.write(&ConfigPath::new(&tile_name(A,D,key,tile)).unwrap(),&tile_encode(&disk,tile)).unwrap();
  let mut l=Level::new();l.pending=vec![(1,1),(2,1)];l.built_cols=128;
  assert!(restore_region(&files,A,D,key,&mut l,tile,tile,10));
  assert_eq!(l.built_cols,128);assert!(l.dirty_cells.is_empty());
  let (ask,_,_)=plan_acquisition(&mut l,32);assert_eq!(ask,vec![(2,1)]);
  files.fail_read.set(true);
  assert!(restore_region(&files,A,D,key,&mut l,tile,tile,20));
  assert_eq!(l.cells[&(1,1)].color,0xff123456);
 }
 #[test] fn disk_error_is_not_unexplored_and_recovers_without_starving_neighbors(){
  let files=Files::default();let key=(1,0,0);let mut l=Level::new();
  l.pending=vec![(1,1),(65,1)];l.built_cols=128;
  files.fail_read.set(true);
  assert!(!restore_region(&files,A,D,key,&mut l,(0,0),(0,0),10));
  files.fail_read.set(false);
  assert!(restore_region(&files,A,D,key,&mut l,(1,0),(0,0),10));
  let (ask,_,processed)=plan_acquisition(&mut l,32);assert_eq!(ask,vec![(65,1)]);assert_eq!(processed,2);
  assert!(l.disk_waiting.contains(&(0,0)));
  assert!(restore_region(&files,A,D,key,&mut l,(0,0),(0,0),3000));
  assert_eq!(l.built_cols,-1);assert!(l.disk_waiting.is_empty());
  assert_eq!(plan_acquisition(&mut l,32).0,vec![(1,1),(65,1)]);
 }
 const A:&str="sp_world_a_1234";const B:&str="sp_world_b_5678";const D:&str="minecraft:overworld";const E:&str="minecraft:the_end";
 fn c(color:u32)->Cell{Cell{y:70,top:71,color,biome:0xffeeffff,sky_light:15,block_light:6,..Default::default()}}
 fn legacy_file(world:&str,dimensions:usize,layers:usize)->Vec<u8>{
  let _=world;let mut out=CACHE_MAGIC.to_vec();out.extend_from_slice(&(dimensions as u32).to_le_bytes());
  for i in 0..dimensions{let dim=if i==0{D}else{E};put_string(&mut out,dim).unwrap();for v in [1.,2.,1.0_f64]{out.extend_from_slice(&v.to_le_bytes());}out.push(1);out.extend_from_slice(&(layers as u32).to_le_bytes());
   for j in 0..layers{out.extend_from_slice(&((j+1)as i32).to_le_bytes());out.push(0);out.extend_from_slice(&0i32.to_le_bytes());out.extend_from_slice(&1u32.to_le_bytes());
    for v in [i as u32,j as u32,70,71,0xffaa0000+j as u32,0xff123456]{out.extend_from_slice(&v.to_le_bytes());}out.extend_from_slice(&[15,3]);
   }
  }out
 }
 #[test] fn legacy_eight_layers_keep_following_dimension_and_small_samples(){
  let old=legacy_file(A,2,MAX_ARCHIVE_LEVELS);let loaded=decode_checkpoint(&old,A,true).unwrap();
  assert_eq!(loaded[D].levels.len(),8);assert_eq!(loaded[E].levels.len(),8);assert_eq!(loaded[E].levels[&(8,0,0)].cells[&(1,7)].color,0xffaa0007);
  assert_eq!(dirty_pixels(&loaded),16);assert!(decode_checkpoint(&old[..old.len()-1],A,true).is_none());
  assert!(decode_checkpoint(&legacy_file(A,2,9),A,true).is_none());
 }
 #[test] fn checkpoint_round_trip_only_pending_pixels_and_exact_world(){
  let mut caches=HashMap::new();let mut cache=DimCache::new();cache.center_x=42.;let mut level=Level::new();let k=(1,0,0);
  insert_cell(&mut level,k,(-65,63),c(0xff111111));insert_cell(&mut level,k,(130,-2),c(0xff222222));
  level.legacy_cells.insert((130,-2));insert_cell_inner(&mut level,k,(10,10),c(0xff333333),false);cache.levels.insert(k,level);caches.insert(D.to_string(),cache);
  let bytes=encode_checkpoint(A,&caches).unwrap();let v=decode_checkpoint(&bytes,A,false).unwrap();let l=&v[D].levels[&k];
  assert_eq!(dirty_pixels(&v),2);assert_eq!(v[D].center_x,42.);assert!(!l.cells.contains_key(&(10,10)));
  assert!(l.legacy_cells.contains(&(130,-2)));assert!(!l.legacy_cells.contains(&(-65,63)));
  assert!(decode_checkpoint(&bytes,B,false).is_none());assert!(decode_checkpoint(&bytes[..bytes.len()-1],A,false).is_none());
 }
 #[test] fn cave_view_preferences_are_per_dimension_and_automatic_only_in_live_world(){
  let n="minecraft:the_nether";
  let mut overworld=DimCache::for_dim(D);let mut nether=DimCache::for_dim(n);let end=DimCache::for_dim(E);
  assert_eq!(overworld.cave.key(4),(4,0,0));assert_eq!(nether.cave.key(4),(4,CAVE_FLOOR,64));assert_eq!(end.cave.mode,0);
  nether.cave.observe(Some(31.0));assert_eq!(nether.cave.y,32);
  nether.cave.observe(None);assert_eq!(nether.cave.y,32);
  overworld.cave.mode=1;overworld.cave.observe(Some(-23.0));assert_eq!(overworld.cave.key(1),(1,1,-24));
  overworld.cave.step(8);overworld.cave.observe(Some(140.0));assert_eq!(overworld.cave.key(1),(1,1,-16));
  assert_eq!(nether.cave.key(4),(4,CAVE_FLOOR,32));assert!(!overworld.cave.auto);
  let mut caches=HashMap::new();caches.insert(D.into(),overworld);caches.insert(n.into(),nether);caches.insert(E.into(),end);
  let b=encode_checkpoint(A,&caches).unwrap();
  let decoded=decode_checkpoint(&b,A,false).unwrap();
  assert_eq!(decoded[D].cave,caches[D].cave);assert_eq!(decoded[n].cave,caches[n].cave);assert_eq!(decoded[E].cave,caches[E].cave);
  assert!(decode_checkpoint(&b,B,false).is_none());
 }
 #[test] fn v3_checkpoint_migrates_cave_defaults_without_losing_pending_pixels(){
  let n="minecraft:the_nether";
  let mut b=STATE_MAGIC_V3.to_vec();put_string(&mut b,A).unwrap();b.extend_from_slice(&2u32.to_le_bytes());
  for dim in [D,n]{
   put_string(&mut b,dim).unwrap();for v in [8.,16.,1.0_f64]{b.extend_from_slice(&v.to_le_bytes());}b.push(1);
   b.extend_from_slice(&1u32.to_le_bytes());b.extend_from_slice(&1i32.to_le_bytes());b.push(0);b.extend_from_slice(&0i32.to_le_bytes());b.extend_from_slice(&1u32.to_le_bytes());
   for v in [1u32,2,70,71,0xff123456,0xff112233]{b.extend_from_slice(&v.to_le_bytes())};b.extend_from_slice(&[15,5,0]);
  }
  let loaded=decode_checkpoint(&b,A,false).unwrap();assert_eq!(dirty_pixels(&loaded),2);
  assert_eq!(loaded[D].cave,CaveView::for_dim(D));assert_eq!(loaded[n].cave,CaveView::for_dim(n));
  let converted=encode_checkpoint(A,&loaded).unwrap();assert_eq!(&converted[..8],STATE_MAGIC);
  let restored=decode_checkpoint(&converted,A,false).unwrap();assert_eq!(dirty_pixels(&restored),2);
  assert_eq!(restored[n].levels[&(1,0,0)].cells[&(1,2)].color,0xff123456);
  let mut one=HashMap::new();one.insert(n.to_string(),DimCache::for_dim(n));
  let mut data=encode_checkpoint(A,&one).unwrap();
  let offset=8+4+A.len()+4+4+n.len()+24+1;
  data[offset]=3;assert!(decode_checkpoint(&data,A,false).is_none());
 }
 #[test] fn cave_projection_ignores_ceilings_and_uncoloured_non_air(){
  use CaveVoxel::*;
  assert_eq!(projected_floor(10,[Some(Block(1)),Some(Block(1)),Some(Air),Some(Air),Some(Block(42))]),Ok(Some((42,6))));
  assert_eq!(projected_floor(10,[Some(Block(1)),Some(Block(2))]),Ok(None));
  assert_eq!(projected_floor_at(10,7,[Some(Air),Some(Block(99)),Some(Block(99)),Some(Air),Some(Air),Some(Block(42))]),Ok(Some((42,5))));
  assert_eq!(snap_cave_y(-23.),-24);assert_eq!(snap_cave_y(34.),36);
  assert_eq!(projected_floor(10,[Some(Air),Some(Block(0)),Some(Block(42))]),Ok(None));
  assert_eq!(projected_floor(10,[Some(Air),None,Some(Block(42))]),Err(()));
  assert_eq!(projected_floor(-10,[Some(Air),Some(Block(42)),None]),Ok(Some((42,-11))));
  assert!(is_air_name("minecraft:cave_air"));assert!(is_air_name("minecraft:void_air"));
  assert!(!is_air_name("minecraft:glass"));assert!(!is_air_name("example:air"));
 }
 #[test] fn cave_window_clips_real_dimension_bounds(){
  assert_eq!(cave_window(-64,-64,384),Some((-61,-64)));
  assert_eq!(cave_window(128,0,128),Some((127,116)));
  assert_eq!(cave_window(64,0,128),Some((67,52)));
  assert_eq!(cave_window(-64,0,128),None);
  assert_eq!(cave_window(320,0,128),None);
 }
 #[test] fn v4_exact_slice_and_v5_floor_terrain_remain_distinct(){
  let mut cache=DimCache::for_dim(D);cache.cave.mode=1;
  let k1=(1,1,64);let k2=(1,CAVE_FLOOR,64);
  let mut slice=Level::new();let mut floor=Level::new();
  insert_cell(&mut slice,k1,(1,2),c(0xff111111));
  insert_cell(&mut floor,k2,(1,2),c(0xff222222));
  cache.levels.insert(k1,slice);let mut caches=HashMap::new();caches.insert(D.into(),cache);
  let mut v4=encode_checkpoint(A,&caches).unwrap();v4[..8].copy_from_slice(STATE_MAGIC_V4);
  let mut loaded=decode_checkpoint(&v4,A,false).unwrap();
  assert_eq!(loaded[D].cave.mode,1);assert_eq!(loaded[D].levels[&k1].cells[&(1,2)].color,0xff111111);
  let c=loaded.get_mut(D).unwrap();c.cave.mode=CAVE_FLOOR;c.levels.insert(k2,floor);
  let v5=encode_checkpoint(A,&loaded).unwrap();let loaded=decode_checkpoint(&v5,A,false).unwrap();
  assert_eq!(loaded[D].cave.mode,CAVE_FLOOR);assert_eq!(loaded[D].levels[&k1].cells[&(1,2)].color,0xff111111);
  assert_eq!(loaded[D].levels[&k2].cells[&(1,2)].color,0xff222222);
  assert_ne!(tile_name(A,D,k1,(0,0)),tile_name(A,D,k2,(0,0)));
  let mut invalid=v5;invalid[..8].copy_from_slice(STATE_MAGIC_V4);
  assert!(decode_checkpoint(&invalid,A,false).is_none());
 }
 #[test] fn failed_checkpoint_and_failed_merge_preserve_all_prior_bytes_and_pending(){
  let f=Files::default();let k=(1,0,0);let tile=(0,0);let mut l=Level::new();let pt=(2,3);insert_cell(&mut l,k,pt,c(0xff010101));
  let path=ConfigPath::new(&tile_name(A,D,k,tile)).unwrap();let mut disk=HashMap::new();disk.insert((20,20),c(0xff999999));f.write(&path,&tile_encode(&disk,tile)).unwrap();let before=f.read(&path).unwrap();
  f.fail_write.set(true);assert!(write_tile(&f,A,D,k,tile,&l).is_none());assert_eq!(f.read(&path).unwrap(),before);assert!(l.dirty_cells.contains(&pt));
  f.fail_write.set(false);f.fail_read.set(true);assert!(write_tile(&f,A,D,k,tile,&l).is_none());f.fail_read.set(false);assert_eq!(f.read(&path).unwrap(),before);
  f.write(&path,b"corrupt").unwrap();assert!(write_tile(&f,A,D,k,tile,&l).is_none());assert_eq!(f.read(&path).unwrap(),b"corrupt");
  let mut caches=HashMap::new();let mut cache=DimCache::new();cache.levels.insert(k,l);caches.insert(D.into(),cache);
  assert!(write_checkpoint(&f,A,&caches));let p=ConfigPath::new(&state_file_name(A)).unwrap();let original=f.read(&p).unwrap();
  f.fail_write.set(true);assert!(!write_checkpoint(&f,A,&HashMap::new()));assert_eq!(f.read(&p).unwrap(),original);
 }
 #[test] fn replay_is_idempotent_respects_legacy_and_checkpoint_clear(){
  let f=Files::default();let k=(1,0,0);let tile=(0,0);let old=legacy_file(A,2,8);f.write(&ConfigPath::new(&cache_file_name(A)).unwrap(),&old).unwrap();
  let (mut caches,replay)=load_archive(&f,A).unwrap();assert!(replay);
  let new_pt=(2,3);let stale_pt=(0,0);let l=caches.get_mut(D).unwrap().levels.get_mut(&k).unwrap();insert_cell(l,k,new_pt,c(0xff252525));
  let mut disk=HashMap::new();disk.insert(stale_pt,c(0xff777777));disk.insert((20,20),c(0xff999999));
  f.write(&ConfigPath::new(&tile_name(A,D,k,tile)).unwrap(),&tile_encode(&disk,tile)).unwrap();
  assert!(write_checkpoint(&f,A,&caches));
  // Crash after a partially replayed region: the checkpoint remains intact.
  let (mut replayed,waiting)=load_archive(&f,A).unwrap();assert!(waiting);let l=replayed.get_mut(D).unwrap().levels.get_mut(&k).unwrap();
  let saved=write_tile(&f,A,D,k,tile,l).unwrap();assert_eq!(saved[&stale_pt].color,0xff777777);assert_eq!(saved[&new_pt].color,0xff252525);assert_eq!(saved[&(20,20)].color,0xff999999);
  acknowledge_tile(l,k,tile,&saved);assert_eq!(l.cells[&stale_pt].color,0xff777777);assert!(l.dirty_cells.is_empty());
  let (mut all,again)=load_archive(&f,A).unwrap();assert!(again);for (dim,cache) in &mut all{for (&key,level) in &mut cache.levels{let tiles:Vec<_>=level.dirty_tiles.iter().copied().collect();for t in tiles{let merged=write_tile(&f,A,dim,key,t,level).unwrap();acknowledge_tile(level,key,t,&merged);}}}
  assert_eq!(dirty_pixels(&all),0);assert!(write_checkpoint(&f,A,&all));let(restored,waiting)=load_archive(&f,A).unwrap();assert!(!waiting);assert_eq!(dirty_pixels(&restored),0);
  assert_eq!(f.read(&ConfigPath::new(&cache_file_name(A)).unwrap()).unwrap(),old);let (other,pending)=load_archive(&f,B).unwrap();assert!(other.is_empty()&&!pending);
 }
 #[test] fn partial_traveled_chunks_survive_region_flush_and_reopen(){
  let f=Files::default();let key=(1,0,0);let mut l=Level::new();
  let old=(-1,0);let current=(0,0);let old_pixel=(-16,1);let new_pixel=(0,1);
  l.background.visit(old,false);assert_eq!(l.background.pending.pop_front(),Some((old,0)));
  insert_cell(&mut l,key,old_pixel,c(0xff112233));l.background.finish_batch(old,16,false);
  l.background.retain_near(current,4);l.background.visit(current,false);
  assert_eq!(l.background.pending.pop_front(),Some((current,0)));
  insert_cell(&mut l,key,new_pixel,c(0xff445566));
  assert!(!complete_chunk(&l,old)&&!complete_chunk(&l,current));
  for tile in [tile_of(old_pixel),tile_of(new_pixel)]{
   let merged=write_tile(&f,A,D,key,tile,&l).unwrap();
   acknowledge_tile(&mut l,key,tile,&merged);
  }
  assert!(l.dirty_cells.is_empty());
  let mut fresh=Level::new();
  for tile in [tile_of(old_pixel),tile_of(new_pixel)]{
   assert!(restore_region(&f,A,D,key,&mut fresh,tile,(0,0),10));
  }
  assert_eq!(display_sample(Some(&fresh),old_pixel).unwrap().color,0xff112233);
  assert_eq!(display_sample(Some(&fresh),new_pixel).unwrap().color,0xff445566);
  assert!(display_sample(Some(&fresh),(-15,1)).is_none());
  let mut batch=Vec::new();
  assert_eq!(render_recorded_chunks(&fresh,[0.,0.,64.,64.],[0.,0.],1.,0,&mut batch),2);
 }
 #[test] fn confirmed_empty_survives_checkpoint_and_tile_merge_without_erasing_unknown_or_other_cells(){
  let k=(1,1,65);let pt=(2,3);let other=(20,20);let tile=(0,0);let f=Files::default();
  let mut level=Level::new();let color=c(0xff112233);let empty=Cell::empty_at(65);
  insert_cell_inner(&mut level,k,pt,color,false);
  insert_cell(&mut level,k,pt,Cell::default());assert_eq!(level.cells[&pt],Cell{shaded:level.cells[&pt].shaded,..color});
  insert_cell(&mut level,k,pt,empty);
  assert!(recorded_sample(&level,pt)&&level.cells[&pt].confirmed_empty&&level.dirty_cells.contains(&pt));
  insert_cell(&mut level,k,pt,Cell::default());assert_eq!(level.cells[&pt],empty);
  let mut cached=DimCache::for_dim(D);cached.levels.insert(k,level);
  let mut caches=HashMap::new();caches.insert(D.into(),cached);
  assert!(write_checkpoint(&f,A,&caches));let(mut replay,waiting)=load_archive(&f,A).unwrap();assert!(waiting);
  let level=replay.get_mut(D).unwrap().levels.get_mut(&k).unwrap();assert_eq!(level.cells[&pt],empty);
  let path=ConfigPath::new(&tile_name(A,D,k,tile)).unwrap();
  let disk=[(pt,color),(other,c(0xff445566))].into_iter().collect();
  let old=tile_encode(&disk,tile);f.write(&path,&old).unwrap();
  f.fail_write.set(true);assert!(write_tile(&f,A,D,k,tile,level).is_none());assert_eq!(f.read(&path).unwrap(),old);
  f.fail_write.set(false);let merged=write_tile(&f,A,D,k,tile,level).unwrap();assert_eq!(merged[&pt],empty);
  assert_eq!(merged[&other].color,0xff445566);acknowledge_tile(level,k,tile,&merged);assert!(level.dirty_cells.is_empty());
  let disk=read_tile_files(&f,A,D,k,tile).unwrap();assert_eq!(disk[&pt],empty);
  let mut fresh=Level::new();insert_cell_inner(&mut fresh,k,pt,disk[&pt],false);assert!(fresh.dirty_cells.is_empty());
  let coarse_key=(4,1,65);let mut coarse=Level::new();insert_cell(&mut coarse,coarse_key,(1,1),color);
  assert_eq!(display_sample(Some(&fresh),pt),Some(empty)); // recorded even in a partial chunk
  assert!(display_sample(None,pt).is_none()); // no coarse fill
  insert_cell(&mut fresh,k,pt,color);assert!(fresh.cells[&pt].color!=0&&fresh.dirty_cells.contains(&pt));
  let old_unknown=Cell::default();let bytes=tile_encode(&HashMap::from([(pt,old_unknown)]),tile);
  assert!(tile_decode(&bytes,tile).unwrap().is_empty());
  let mut legacy_overlap=HashMap::from([(pt,empty)]);merge_tile_cell(&mut legacy_overlap,pt,color,true);
  assert_eq!(legacy_overlap[&pt],empty);
 }
 #[test] fn disk_reads_are_not_new_observations_and_zero_probe_does_not_drop_pending(){
  let mut l=Level::new();let k=(1,0,0);let p=(1,1);insert_cell_inner(&mut l,k,p,c(0xff010101),false);assert!(l.dirty_cells.is_empty());
  insert_cell(&mut l,k,p,c(0xff020202));assert!(l.dirty_cells.contains(&p));insert_cell(&mut l,k,p,Cell::default());assert_eq!(l.cells[&p].color,0xff020202);assert!(l.dirty_cells.contains(&p));
 }
}

#[cfg(test)]
mod waypoint_editor_layout_tests{
 use super::*;
 #[test]fn dimension_buttons_convert_only_xz_and_manual_toggle_keeps_values(){
  let screen=[320.,240.];let l=dialog_widget_rects(screen);let mut widgets=Widgets::new();
  let field=widgets.add_text_field(TextField::new(l.name,28));
  let coords=std::array::from_fn(|i|widgets.add_text_field(TextField::new(l.coords[i],18)));
  for(i,v)in ["-123.456789","72.125","64.125"].into_iter().enumerate(){widgets.text_field_mut(coords[i]).unwrap().set_value(v);}
  let dim_prev=widgets.add_button(Button::new(l.prev,Text::literal("<")));
  let dim_next=widgets.add_button(Button::new(l.next,Text::literal(">")));
  let auto_button=widgets.add_button(Button::new(l.auto,Text::literal("auto")));
  let save=widgets.add_button(Button::new(l.save,Text::literal("save")));
  let cancel=widgets.add_button(Button::new(l.cancel,Text::literal("cancel")));
  let mut dialog=Dialog{widgets,field,coords,dim_prev,dim_next,auto_button,dim_choices:vec!["minecraft:overworld".into(),"minecraft:the_nether".into(),"custom:unknown".into()],auto:true,anchor:None,warning:String::new(),archive:"test_no_actual_archive".into(),screen,save,cancel,color:0,icon:0,icon_buttons:vec![],dim:"minecraft:overworld".into(),editing:None};
  assert!(dialog_button(&mut dialog,dim_next)==DialogAction::Stay);
  let p=coordinate_fields(&dialog);assert_eq!(dialog.dim,"minecraft:the_nether");
  assert_eq!(p,["-15.432099","72.125","8.015625"]);
  assert!(dialog_button(&mut dialog,dim_prev)==DialogAction::Stay);assert_eq!(coordinate_fields(&dialog),["-123.456789","72.125","64.125"]);
  dialog_button(&mut dialog,auto_button);dialog_button(&mut dialog,dim_next);assert_eq!(coordinate_fields(&dialog),["-123.456789","72.125","64.125"]);
  dialog_button(&mut dialog,auto_button);dialog_button(&mut dialog,dim_next);assert_eq!(dialog.dim,"custom:unknown");assert!(dialog.warning.contains("未知"));
  assert_eq!(coordinate_fields(&dialog),["-123.456789","72.125","64.125"]);
  assert!(dialog_button(&mut dialog,save)==DialogAction::Save);assert!(dialog_button(&mut dialog,cancel)==DialogAction::Cancel);
 }
 #[test]fn full_editor_controls_fit_phone_and_tablet(){
  for screen in [[240.,180.],[320.,240.],[480.,270.],[1024.,768.]]{
   let l=dialog_widget_rects(screen);let d=l.rect;
   let mut controls=vec![l.name,l.prev,l.next,l.auto,l.save,l.cancel];
   controls.extend(l.coords);controls.extend(swatch_rects(d));controls.extend(icon_button_rects(d));
   for (i,r) in controls.iter().enumerate(){
    assert!(r[0]>=d[0]&&r[1]>=d[1]&&r[0]+r[2]<=d[0]+d[2]+0.01&&r[1]+r[3]<=d[1]+d[3]+0.01&&r[2]>0.&&r[3]>0.,"{screen:?} {r:?}");
    for b in &controls[..i]{assert!(r[0]+r[2]<=b[0]+0.01||b[0]+b[2]<=r[0]+0.01||r[1]+r[3]<=b[1]+0.01||b[1]+b[3]<=r[1]+0.01,"overlap {screen:?} {r:?} {b:?}");}
   }
  }
 }
}


#[cfg(test)]
#[test]
fn chunk_selection_geometry_is_negative_safe_bounded_and_scoped(){
    let area=[0.0,0.0,100.0,100.0];
    assert_eq!(chunk_at_view([49.0,49.0],area,0.0,0.0,1.0),Some([-1,-1]));
    assert_eq!(chunk_at_view([50.0,50.0],area,0.0,0.0,1.0),Some([0,0]));
    assert_eq!(chunk_at_view([-100.0,200.0],area,0.0,0.0,1.0),Some([-4,3]));
    assert_eq!(chunk_at_view([50.0,50.0],area,0.0,0.0,f64::NAN),None);
    let r=ChunkRange{from:[1,0],to:[-2,-1],dim:"minecraft:overworld".into(),archive:"map_a".into()};
    assert_eq!(r.bounds(),([-2,-1],[1,0]));assert_eq!(r.count(),8);
    assert_eq!(chunk_range_rect(&r,area,0.0,0.0,1.0),Some([18.0,34.0,64.0,32.0]));
    assert_eq!(chunk_range_rect(&r,area,1000.0,1000.0,1.0),None);
    assert!(r.current_for("minecraft:overworld","map_a"));
    assert!(!r.current_for("minecraft:the_nether","map_a"));
    assert!(!r.current_for("minecraft:overworld","map_b"));
    for screen in [[176.0,240.0],[320.0,200.0],[1024.0,768.0]]{
        let [x,y,w,h]=chunk_arm_rect(screen);
        assert!(x>=0.0&&y>=0.0&&x+w<=screen[0]&&y+h<=screen[1]);
    }
}

#[cfg(test)]
#[test]fn actual_map_input_arms_right_drag_and_coordinate_jump(){
 let mut st=Maps{
    caches:HashMap::new(),current:"minecraft:overworld".into(),tab:0,grid:false,selected:None,drag:None,chunk_selection:None,chunk_armed:false,frames:0,markers:Vec::new(),marker_dim:String::new(),marker_at:0,menu:None,dialog:None,jump:None,info:None,list_open:false,color_mode:0,slime:false,dims:Vec::new(),tab_page:0,dirty:false,recovering:false,storage_blocked:false,save_error:false,flush_cursor:0,world_key:"test-archive".into(),last_death:None,show_waypoints:true,lod_blocks:0.,lod_chunks:0,lod_age:0,notice:None,terrain:Terrain::new()
 };
 let dim=st.current.clone();let mut cache=DimCache::for_dim(&dim);cache.center_x=-1.;cache.center_z=-1.;cache.scale=1.;cache.follow=true;st.caches.insert(dim.clone(),cache);
 let screen=[400.,240.];let area=map_rect(screen);let p=[area[2]*0.5,area[3]*0.5];
 assert!(start_map_drag(&mut st,p,screen,1));
 let d=st.drag.as_ref().unwrap();assert_eq!(d.button,1);assert_eq!(d.chunk.as_ref().unwrap().from,[-1,-1]);assert!(!d.moved);
 assert!(!start_map_drag(&mut st,p,screen,0));
 assert_eq!(finish_map_drag(&mut st,p,screen,0),None);assert!(st.drag.is_some());
 assert_eq!(finish_map_drag(&mut st,p,screen,1),Some(p));assert!(st.drag.is_none());assert!(st.menu.is_none());
 assert!(start_map_drag(&mut st,p,screen,1));st.drag.as_mut().unwrap().moved=true;
 let end=[p[0]+40.,p[1]+32.];assert_eq!(finish_map_drag(&mut st,end,screen,1),None);
 assert_eq!(st.chunk_selection.as_ref().unwrap().to,[2,1]);assert!(st.menu.as_ref().unwrap().chunk_range.is_some());
 st.menu=None;st.chunk_selection=None;
 st.chunk_armed=true;assert!(start_map_drag(&mut st,p,screen,0));assert!(st.drag.as_ref().unwrap().touch_selection);
 assert!(!apply_jump(&mut st,"wrong",&dim,[12.,-13.]));assert!(!apply_jump(&mut st,"test-archive","minecraft:the_nether",[12.,-13.]));
 assert!(apply_jump(&mut st,"test-archive",&dim,[12.5,-13.75]));let c=st.caches.get(&dim).unwrap();
 assert_eq!([c.center_x,c.center_z],[12.5,-13.75]);assert!(!c.follow);assert!(st.drag.is_none());assert!(st.dirty);
 assert_eq!(jump_coords(["-29999999.75","0.5"]),Some([-29999999.75,0.5]));
 assert!(jump_coords(["30000000","0"]).is_none()&&jump_coords(["NaN","0"]).is_none()&&jump_coords(["1","-30000001"]).is_none());
}
#[cfg(test)]
#[test]fn jump_controls_and_distance_menu_fit_compact_screens(){
 for screen in [[240.,180.],[320.,200.],[1024.,768.]]{
  let (r,fields,go,cancel)=jump_layout(screen);
  for b in [r,fields[0],fields[1],go,cancel]{
   assert!(b[0]>=0.&&b[1]>=0.&&b[2]>0.&&b[3]>0.&&b[0]+b[2]<=screen[0]&&b[1]+b[3]<=screen[1]);
  }
  for items in [6,7]{let (header,row,n)=menu_layout(screen[1],items,5);assert!(n>=3);assert!(header+row*items as f32+6.<=screen[1]-12.+0.001);}
 }
 assert_eq!(horizontal_distance([0.,80.,0.],[3.,4.]),Some(5.));
 assert_eq!(horizontal_distance([f64::NAN,0.,0.],[1.,1.]),None);
}

#[cfg(test)]
#[test]
fn xaero_clean_map_f1_uses_full_area_and_blocks_hidden_edit_controls(){
    let screen=[320.0,240.0];
    let ordinary=map_rect_mode(screen,false);let clean=map_rect_mode(screen,true);
    assert!(ordinary[3]<clean[3]);assert_eq!(clean,[0.,0.,320.,240.]);
    assert!(hit(clean,[160.,239.]));assert!(!hit(ordinary,[160.,239.]));
    let r=reveal_rect(screen);assert!(r[0]>=0.&&r[0]+r[2]<=screen[0]&&r[1]+r[3]<=screen[1]);
    for k in ["key.keyboard.escape","key.keyboard.m","key.keyboard.p","key.keyboard.w","key.keyboard.minus"]{assert!(hidden_key_allowed(k))}
    for k in ["key.keyboard.delete","key.keyboard.k","key.keyboard.n","key.keyboard.l","key.keyboard.tab","key.keyboard.h"]{assert!(!hidden_key_allowed(k))}
}

#[test]fn world_map_key_repeat_and_transition_guard(){
    assert_eq!(open_key_edge(false,true,true),(true,true));
    assert_eq!(open_key_edge(true,true,true),(true,false));
    assert_eq!(open_key_edge(true,true,false),(true,false));
    assert_eq!(open_key_edge(true,false,false),(false,false));
    assert_eq!(open_key_edge(false,false,true),(true,true));
    assert!(recent_transition(110,Some(100)));
    assert!(!recent_transition(300,Some(100)));
    assert!(!recent_transition(0,Some(100)));
}

#[test]fn normal_checkpoint_keeps_map_visible_but_blocks_new_sampling(){
    assert_eq!(archive_access("a","a",false,false),ArchiveAccess::Ready);
    assert_eq!(archive_access("a","a",false,true),ArchiveAccess::ReadOnly);
    assert_eq!(archive_access("a","a",false,false),ArchiveAccess::Ready);
    assert_eq!(archive_access("a","a",true,true),ArchiveAccess::Unavailable);
    assert_eq!(archive_access("b","a",false,true),ArchiveAccess::Unavailable);
    assert_eq!(archive_access("","a",false,false),ArchiveAccess::Unavailable);
}
