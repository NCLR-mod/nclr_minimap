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
//! 旧版全局文件没有明确归属，0.19.0 保留原样，避免将旧路点错误分配给任意存档。
//!
//! 0.6.0 起 Y 层级是有意义的：建标点时可以填任意一层（看地下矿洞时标那一层）。
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use mod_api::{ClientHost, ConfigFileError, ConfigFiles, ConfigPath};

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
    /// Disabled points remain in the archive and editor, but are never drawn.
    pub(crate) disabled: bool,
    /// Session-only points are never serialized.
    pub(crate) temporary: bool,
    /// A single automatically managed recent-death point per archive.
    pub(crate) auto_death: bool,
}

pub(crate) const ICON_NAMES: [&str; 8] = ["首字母", "星标", "爱心", "旗帜", "家", "骷髅", "菱形", "十字"];

static LIST: Mutex<Vec<Waypoint>> = Mutex::new(Vec::new());
/// 0.17.0：当前内存里的路点属于哪个存档/服务器（空串＝还没加载过）。
static ACTIVE_KEY: Mutex<String> = Mutex::new(String::new());
/// 加路点时轮流用的颜色。
static NEXT: AtomicUsize = AtomicUsize::new(0);


/// 0.17.0：每个存档/服务器一个路点文件，文件名由世界键（存档文件夹名 / 服务器地址）派生。
fn scoped_path(key:&str)->Option<ConfigPath>{
    if key.is_empty()||key.len()>64||!key.bytes().all(|c|c.is_ascii_alphanumeric()||c==b'_'||c==b'-'){return None}
    ConfigPath::new(&format!("nclr_minimap/waypoints_{}.txt",key)).ok()
}

const DEATH_COLOR:u32=0xFF_FF_55_55;
// Old versions did not store a source flag. Match only the exact generated
// names and original automatic marker style/coordinates, not arbitrary names
// beginning with 死亡点. Once saved, the explicit flag takes precedence.
fn legacy_auto_death(name:&str,pos:[f64;3],color:u32,dim:&str,icon:u8)->bool{
    let name=name.trim();
    let generated=name=="死亡点"||name.strip_prefix("死亡点 ").is_some_and(|suffix|{
        suffix.parse::<u32>().ok().is_some_and(|n|n>=2&&n.to_string()==suffix)
    });
    generated&&color==DEATH_COLOR&&!dim.is_empty()&&icon==0
        &&pos.iter().all(|v|v.rem_euclid(1.0)==0.5)
}
fn parse_points(text: &str) -> Option<Vec<Waypoint>> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split('|');
        let (Some(name), Some(x), Some(y), Some(z)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {return None};
        let (Ok(x), Ok(y), Ok(z)) = (x.parse::<f64>(), y.parse::<f64>(), z.parse::<f64>()) else {return None};
        if !(x.is_finite() && y.is_finite() && z.is_finite()) {return None}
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
        let disabled = match parts.next().map(str::trim) { None | Some("") | Some("0") => false, Some("1") => true, _=>return None };
        let auto_death=match parts.next().map(str::trim){
            None|Some("")=>legacy_auto_death(name,[x,y,z],color,&dim,icon),
            Some("0")=>false,Some("1")=>true,_=>return None,
        };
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
            disabled,
            temporary: false,
            auto_death,
        });
    }
    Some(out)
}

fn render_points(list: &[Waypoint]) -> String {
    let mut text = String::from("# 名字|x|y|z|颜色|维度|图标(0-7)|禁用(0/1)|自动死亡点(0/1)\n");
    for point in list.iter().filter(|p| !p.temporary) {
        text.push_str(&format!(
            "{}|{:.6}|{:.6}|{:.6}|{:08X}|{}|{}|{}|{}\n",
            point.name.replace('|', "_"),
            point.pos[0],
            point.pos[1],
            point.pos[2],
            point.color,
            point.dim,
            point.icon,
            u8::from(point.disabled),
            u8::from(point.auto_death)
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

/// Identified world only. If its scoped file is unreadable, neither old-world
/// points nor an empty writable replacement may be exposed. A pre-0.17 global
/// file has no unambiguous owner; retain it untouched instead of assigning it
/// to whichever world happens to be entered first.
fn read_points(files:&dyn ConfigFiles,key:&str)->Option<Vec<Waypoint>>{
    let path=scoped_path(key)?;
    match files.read(&path){
        Ok(bytes)=>parse_points(std::str::from_utf8(&bytes).ok()?),
        Err(ConfigFileError::NotFound)=>Some(Vec::new()),Err(_)=>None,
    }
}
pub(crate) fn ensure(host:&dyn ClientHost)->bool{
    let key=crate::map::compute_world_key(host);
    if !key.is_empty()&&*lock(&ACTIVE_KEY)==key{return true}
    *lock(&ACTIVE_KEY)=String::new();lock(&LIST).clear();NEXT.store(0,Ordering::Relaxed);
    if key.is_empty(){return false}
    let Some(list)=read_points(host.config_files(),&key)else{return false};
    NEXT.store(list.len()%COLORS.len(),Ordering::Relaxed);*lock(&LIST)=list;*lock(&ACTIVE_KEY)=key;true
}
pub(crate) fn active_for(host:&dyn ClientHost)->bool{
    let key=crate::map::compute_world_key(host);!key.is_empty()&&*lock(&ACTIVE_KEY)==key
}
// Atomically replace the scoped file first. A failed write leaves the visible
// in-memory list and prior on-disk list unchanged, so a failed edit is not
// reported as saved. ConfigFiles::write is guaranteed atomic by the engine.
fn transact<T>(files:&dyn ConfigFiles,key:&str,list:&mut Vec<Waypoint>,change:impl FnOnce(&mut Vec<Waypoint>)->Option<T>)->Option<T>{
    let path=scoped_path(key)?;let mut staged=list.clone();let result=change(&mut staged)?;
    let old=render_points(list);let new=render_points(&staged);
    if old!=new {files.write(&path,new.as_bytes()).ok()?;}
    *list=staged;Some(result)
}
fn edit<T>(host:&dyn ClientHost,change:impl FnOnce(&mut Vec<Waypoint>)->Option<T>)->Option<T>{
    if !ensure(host){return None}let key=crate::map::compute_world_key(host);
    if key.is_empty()||*lock(&ACTIVE_KEY)!=key{return None}
    transact(host.config_files(),&key,&mut lock(&LIST),change)
}

/// Distinct dimensions for the editor without cloning every waypoint.
pub(crate) fn distinct_dimensions(max:usize)->Vec<String>{
 let mut out=Vec::new();for point in lock(&LIST).iter(){
  if !out.contains(&point.dim){out.push(point.dim.clone());if out.len()>=max{break}}
 }out
}

/// 当前维度该显示的路点（角落小地图用）。
pub(crate) fn visible(host: &dyn ClientHost) -> Vec<Waypoint> {
    if !active_for(host){return Vec::new()}
    enabled_in_dim(&dimension(host))
}

/// 某一维度该显示的路点：同名维度 + 没写维度的（大地图按标签页取）。
pub(crate) fn in_dim(dim: &str) -> Vec<Waypoint> {
    lock(&LIST)
        .iter()
        .filter(|point| point.dim.is_empty() || dim.is_empty() || point.dim == dim)
        .cloned()
        .collect()
}

fn point_visible(p:&Waypoint,dim:&str)->bool{!p.disabled&&(p.dim.is_empty()||dim.is_empty()||p.dim==dim)}
pub(crate) fn enabled_in_dim(dim: &str) -> Vec<Waypoint> {
    lock(&LIST).iter().filter(|p|point_visible(p,dim)).cloned().collect()
}

/// Replace previous automatically generated death points across dimensions
/// in this archive in one transaction. Other waypoints are never deleted.
fn replace_auto_death(list:&mut Vec<Waypoint>,pos:[f64;3],dim:&str)->Option<String>{
    if !pos.iter().all(|v|v.is_finite())||dim.is_empty()||dim.contains(['|','\n','\r']){return None}
    list.retain(|p|!p.auto_death||p.temporary);
    let base="死亡点";
    let mut name=base.to_owned();let mut suffix=2;
    while list.iter().any(|p|p.name==name){name=format!("{base} {suffix}");suffix+=1;}
    list.push(Waypoint{name:name.clone(),pos,color:DEATH_COLOR,dim:dim.to_owned(),icon:0,disabled:false,temporary:false,auto_death:true});
    Some(name)
}
pub(crate) fn record_death(host:&dyn ClientHost,pos:[f64;3],dim:&str)->Option<String>{
    edit(host,|list|replace_auto_death(list,pos,dim))
}

/// 现在一共几个路点（给新路点起名、给默认色号）。
pub(crate) fn clear_temporary(){lock(&LIST).retain(|p|!p.temporary);}

fn push_temporary(list:&mut Vec<Waypoint>,pos:[f64;3],dim:&str)->Option<String>{
    if !pos.iter().all(|p|p.is_finite())||dim.is_empty()||dim.contains(['|','\n','\r'])||list.iter().filter(|p|p.temporary).count()>=128{return None}
    if let Some(p)=list.iter().find(|p|p.temporary&&p.pos==pos&&p.dim==dim){return Some(p.name.clone())}
    let mut n=1;let mut name=format!("临时标点 {n}");while list.iter().any(|p|p.name==name){n+=1;name=format!("临时标点 {n}");}
    list.push(Waypoint{name:name.clone(),pos,color:0xFF_AA_77_FF,dim:dim.into(),icon:7,disabled:false,temporary:true,auto_death:false});Some(name)
}
pub(crate) fn add_temporary(host:&dyn ClientHost,pos:[f64;3],dim:&str)->Option<String>{
    if !ensure(host)||!active_for(host){return None}push_temporary(&mut lock(&LIST),pos,dim)
}
pub(crate) fn make_permanent(host:&dyn ClientHost,name:&str)->Option<()>{
    edit(host,|list|{let p=list.iter_mut().find(|p|p.name==name&&p.temporary)?;p.temporary=false;Some(())})
}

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
    if !pos.iter().all(|v|v.is_finite())||dim.contains(['|','\n','\r']){return None}
    edit(host,|list|{
        let clean:String=name.chars().filter(|c|!c.is_control()).take(28).collect::<String>().replace('|',"_");
        let base=if clean.trim().is_empty(){format!("标点 {}",list.len()+1)}else{clean.trim().to_owned()};
        let mut name=base.clone();let mut suffix=2;
        while list.iter().any(|p|p.name==name){name=format!("{base} {suffix}");suffix+=1;}
        list.push(Waypoint{name:name.clone(),pos,color,dim:dim.to_owned(),icon:icon%ICON_NAMES.len()as u8,disabled:false,temporary:false,auto_death:false});Some(name)
    })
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
    if !pos.iter().all(|v|v.is_finite())||dim.contains(['|','\n','\r']){return None}
    edit(host,|list|{
        let clean:String=name.chars().filter(|c|!c.is_control()).take(28).collect::<String>().replace('|',"_");
        let base=if clean.trim().is_empty(){old_name.to_owned()}else{clean.trim().to_owned()};
        let index=list.iter().position(|p|p.name==old_name)?;let mut final_name=base.clone();let mut suffix=2;
        while list.iter().enumerate().any(|(i,p)|i!=index&&p.name==final_name){final_name=format!("{base} {suffix}");suffix+=1;}
        let p=&mut list[index];p.name=final_name.clone();p.pos=pos;p.color=color;p.dim=dim.to_owned();p.icon=icon%ICON_NAMES.len()as u8;Some(final_name)
    })
}

/// Toggle the saved point atomically; a failed write leaves every renderer unchanged.
pub(crate) fn toggle_disabled(host:&dyn ClientHost,name:&str)->Option<bool>{
    edit(host,|list|{let p=list.iter_mut().find(|p|p.name==name)?;p.disabled=!p.disabled;Some(p.disabled)})
}

/// 0.14.0：轮换标点图标（Xaero 路点图标样式），返回新的图标编号。
pub(crate) fn cycle_icon(host: &dyn ClientHost, name: &str) -> Option<u8> {
    edit(host,|list|{let p=list.iter_mut().find(|p|p.name==name)?;p.icon=(p.icon+1)%ICON_NAMES.len() as u8;Some(p.icon)})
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
    edit(host,|list|{let index=list.iter().position(|p|p.name==name)?;Some(list.remove(index))})
}

#[cfg(test)]
mod tests {
 use super::*;use mod_api::{ConfigEntry,ConfigStat};use std::cell::{Cell,RefCell};use std::collections::HashMap;
 #[derive(Default)]struct Files{data:RefCell<HashMap<String,Vec<u8>>>,fail:Cell<bool>,read_error:Cell<bool>}
 impl ConfigFiles for Files{
  fn read(&self,p:&ConfigPath)->Result<Vec<u8>,ConfigFileError>{if self.read_error.get(){return Err(ConfigFileError::Io("read error".into()))}self.data.borrow().get(&String::from(p)).cloned().ok_or(ConfigFileError::NotFound)}
  fn write(&self,p:&ConfigPath,b:&[u8])->Result<(),ConfigFileError>{if self.fail.get(){return Err(ConfigFileError::Io("disk full".into()))}self.data.borrow_mut().insert(String::from(p),b.to_vec());Ok(())}
  fn list(&self,_:&ConfigPath,_:Option<&str>,_:u32)->Result<Vec<ConfigEntry>,ConfigFileError>{Ok(vec![])}
  fn stat(&self,_:&ConfigPath)->Result<Option<ConfigStat>,ConfigFileError>{Ok(None)}
  fn delete(&self,_:&ConfigPath)->Result<(),ConfigFileError>{panic!("must not delete unscoped archive")}
 }
 fn point(name:&str)->Waypoint{Waypoint{name:name.into(),pos:[-32.,64.,127.],dim:"minecraft:overworld".into(),color:0xffffaa00,icon:4,disabled:false,temporary:false,auto_death:false}}
 #[test]fn latest_death_replaces_legacy_and_new_points_without_touching_manual(){
  let mut list=parse_points("死亡点|-32.5|64.5|127.5|FFFF5555|minecraft:overworld|0|0\n死亡点 2|1.5|20.5|3.5|FFFF5555|minecraft:the_nether|0|0\n死亡点附近的家|5|64|5|FFFF5555|minecraft:overworld|0|0\n死亡点 3|1.5|2.5|3.5|FFFF5555|minecraft:overworld|0|0|0").unwrap();
  assert!(list[0].auto_death&&list[1].auto_death);
  assert!(!list[2].auto_death&&!list[3].auto_death);
  assert_eq!(replace_auto_death(&mut list,[4.5,60.5,5.5],"minecraft:the_end").as_deref(),Some("死亡点"));
  assert_eq!(list.len(),3);
  assert_eq!(list.iter().filter(|p|p.auto_death).count(),1);
  assert_eq!(list.iter().find(|p|p.auto_death).unwrap().dim,"minecraft:the_end");
  let mut roundtrip=parse_points(&render_points(&list)).unwrap();
  replace_auto_death(&mut roundtrip,[4.5,61.5,5.5],"minecraft:the_end").unwrap();
  assert_eq!(roundtrip.len(),3);assert_eq!(roundtrip.iter().find(|p|p.auto_death).unwrap().pos,[4.5,61.5,5.5]);
  assert!(roundtrip.iter().any(|p|p.name=="死亡点 3"&&!p.auto_death));
 }
 #[test]fn death_overwrite_is_atomic_and_remains_archive_scoped(){
  let f=Files::default();let key="sp_A_1234";let other="sp_B_5678";let mut list=vec![point("Home")];
  assert!(transact(&f,key,&mut list,|l|replace_auto_death(l,[1.5,2.5,3.5],"minecraft:overworld")).is_some());
  let path=scoped_path(key).unwrap();let old=f.read(&path).unwrap();
  f.fail.set(true);
  assert!(transact(&f,key,&mut list,|l|replace_auto_death(l,[20.5,10.5,1.5],"minecraft:the_nether")).is_none());
  assert_eq!(f.read(&path).unwrap(),old);
  assert_eq!(list.iter().find(|p|p.auto_death).unwrap().pos,[1.5,2.5,3.5]);
  f.fail.set(false);
  assert!(transact(&f,key,&mut list,|l|replace_auto_death(l,[20.5,10.5,1.5],"minecraft:the_nether")).is_some());
  assert_eq!(read_points(&f,key).unwrap().len(),2);
  assert!(read_points(&f,other).unwrap().is_empty());
 }
 #[test]fn legacy_and_precise_waypoints_keep_coordinate_precision(){
  let old=parse_points("Home|-32.50|64.00|127.25|FFFFAA00|minecraft:overworld|4").unwrap();
  assert_eq!(old[0].pos,[-32.5,64.,127.25]);let mut p=point("Precise");p.pos=[-123.456789,64.0625,0.123456];p.dim="custom:dimension".into();
  let result=parse_points(&render_points(&[p.clone()])).unwrap();
  assert_eq!(result[0].pos,p.pos);assert_eq!(result[0].dim,p.dim);assert_eq!(result[0].icon,4);
 }
 #[test]fn disabled_waypoint_roundtrip_and_failed_edit(){
  let f=Files::default();let key="sp_A_1234";let mut list=vec![point("Home"),point("Mine")];let path=scoped_path(key).unwrap();
  f.write(&path,render_points(&list).as_bytes()).unwrap();
  assert!(!parse_points("Home|0|64|0|FFFFAA00|minecraft:overworld|4").unwrap()[0].disabled);
  f.fail.set(true);assert!(transact(&f,key,&mut list,|l|{l[0].disabled=true;Some(())}).is_none());assert!(!list[0].disabled);
  f.fail.set(false);assert!(transact(&f,key,&mut list,|l|{l[0].disabled=true;Some(())}).is_some());
  let saved=read_points(&f,key).unwrap();assert!(saved[0].disabled);assert!(!saved[1].disabled);assert_eq!(saved[0].name,"Home");assert!(!point_visible(&saved[0],"minecraft:overworld"));assert!(point_visible(&saved[1],"minecraft:overworld"));assert!(!point_visible(&saved[1],"minecraft:the_nether"));
  assert!(parse_points("Home|0|64|0|FFFFAA00|minecraft:overworld|4|bad").is_none());
 }
 #[test]fn temporary_points_never_write_and_promotion_requires_success(){
  let f=Files::default();let key="sp_A_1234";let path=scoped_path(key).unwrap();let mut list=vec![point("Permanent")];
  f.write(&path,render_points(&list).as_bytes()).unwrap();let prior=f.read(&path).unwrap();
  let name=push_temporary(&mut list,[1.,2.,3.],"minecraft:overworld").unwrap();
  assert_eq!(push_temporary(&mut list,[1.,2.,3.],"minecraft:overworld").unwrap(),name);
  assert_eq!(list.len(),2);assert!(point_visible(&list[1],"minecraft:overworld"));assert!(!point_visible(&list[1],"minecraft:the_nether"));
  assert_eq!(render_points(&list).as_bytes(),prior);f.fail.set(true);
  assert!(transact(&f,key,&mut list,|l|{l[1].disabled=true;Some(())}).is_some());
  assert!(transact(&f,key,&mut list,|l|{l[1].temporary=false;Some(())}).is_none());assert!(list[1].temporary);
  assert_eq!(f.read(&path).unwrap(),prior);
  f.fail.set(false);assert!(transact(&f,key,&mut list,|l|{l[1].temporary=false;Some(())}).is_some());
  let saved=read_points(&f,key).unwrap();assert_eq!(saved.len(),2);assert!(!saved[1].temporary);
 }
 #[test]fn failed_waypoint_write_rolls_back_memory_and_disk(){
  let f=Files::default();let key="sp_A_1234";let other="sp_B_5678";let mut list=vec![point("Home")];
  let path=scoped_path(key).unwrap();f.write(&path,render_points(&list).as_bytes()).unwrap();let original=f.read(&path).unwrap();
  f.fail.set(true);assert!(transact(&f,key,&mut list,|l|{l.clear();Some(())}).is_none());assert_eq!(list.len(),1);assert_eq!(f.read(&path).unwrap(),original);
  f.fail.set(false);assert!(transact(&f,key,&mut list,|l|{l.push(point("Mine"));Some(())}).is_some());assert_eq!(read_points(&f,key).unwrap().len(),2);assert!(read_points(&f,other).unwrap().is_empty());
 }
 #[test]fn unreadable_waypoint_file_is_not_empty_and_legacy_owner_is_not_guessed(){
  let f=Files::default();let global=ConfigPath::new("nclr_minimap/waypoints.txt").unwrap();let data=render_points(&[point("Unidentified home")]);f.write(&global,data.as_bytes()).unwrap();
  let key="mp_1234";assert!(read_points(&f,key).unwrap().is_empty());assert_eq!(f.read(&global).unwrap(),data.as_bytes());
  let p=scoped_path(key).unwrap();f.write(&p,b"broken").unwrap();assert!(read_points(&f,key).is_none());assert_eq!(f.read(&p).unwrap(),b"broken");
  f.read_error.set(true);assert!(read_points(&f,key).is_none());assert!(scoped_path("").is_none());assert!(scoped_path("../../unrelated").is_none());
 }
}
