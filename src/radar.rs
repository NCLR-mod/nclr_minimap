//! Live nearby-entity heads using the selected game's entity textures.
use std::collections::HashMap;
use std::sync::{LazyLock,Mutex};
use mod_api::{ClientHost,GuiDraw,Identifier,PackType};

#[derive(Clone)]
pub(crate) enum Icon{
    Texture{id:Identifier,uv:[f32;2],src:[i32;2],tex:[i32;2]},
}
#[derive(Clone,Copy)]
struct HeadSpec{paths:&'static [&'static str],base:[i32;2],face:[i32;4]}
fn head(kind:&str)->Option<HeadSpec>{
    let (paths,base,face):(&[&str],[i32;2],[i32;4])=match kind{
        "minecraft:player"=>(&["player/wide/steve","steve"],[64,64],[8,8,8,8]),
        "minecraft:zombie"=>(&["zombie/zombie"],[64,64],[8,8,8,8]),
        "minecraft:husk"=>(&["zombie/husk"],[64,64],[8,8,8,8]),
        "minecraft:drowned"=>(&["zombie/drowned"],[64,64],[8,8,8,8]),
        "minecraft:skeleton"=>(&["skeleton/skeleton"],[64,32],[8,8,8,8]),
        "minecraft:stray"=>(&["skeleton/stray"],[64,32],[8,8,8,8]),
        "minecraft:bogged"=>(&["skeleton/bogged"],[64,32],[8,8,8,8]),
        "minecraft:wither_skeleton"=>(&["skeleton/wither_skeleton"],[64,32],[8,8,8,8]),
        "minecraft:creeper"=>(&["creeper/creeper"],[64,32],[8,8,8,8]),
        "minecraft:enderman"=>(&["enderman/enderman"],[64,32],[8,8,8,8]),
        "minecraft:villager"=>(&["villager/villager"],[64,64],[8,8,8,10]),
        "minecraft:zombie_villager"=>(&["zombie_villager/zombie_villager"],[64,64],[8,8,8,10]),
        "minecraft:witch"=>(&["witch"],[64,128],[8,8,8,10]),
        "minecraft:pillager"=>(&["illager/pillager"],[64,64],[8,8,8,10]),
        "minecraft:vindicator"=>(&["illager/vindicator"],[64,64],[8,8,8,10]),
        "minecraft:evoker"=>(&["illager/evoker"],[64,64],[8,8,8,10]),
        "minecraft:wandering_trader"=>(&["wandering_trader"],[64,64],[8,8,8,10]),
        "minecraft:pig"=>(&["pig/pig_temperate","pig/pig"],[64,32],[8,8,8,8]),
        "minecraft:cow"=>(&["cow/cow_temperate","cow/cow"],[64,32],[6,6,8,8]),
        "minecraft:mooshroom"=>(&["cow/red_mooshroom"],[64,32],[6,6,8,8]),
        "minecraft:sheep"=>(&["sheep/sheep"],[64,32],[8,8,6,6]),
        "minecraft:chicken"=>(&["chicken/chicken_temperate","chicken"],[64,32],[3,3,4,6]),
        "minecraft:spider"=>(&["spider/spider"],[64,32],[40,12,8,8]),
        "minecraft:cave_spider"=>(&["spider/cave_spider"],[64,32],[40,12,8,8]),
        "minecraft:blaze"=>(&["blaze"],[64,32],[8,8,8,8]),
        "minecraft:slime"=>(&["slime/slime"],[64,32],[3,19,6,6]),
        "minecraft:iron_golem"=>(&["iron_golem/iron_golem"],[128,128],[6,6,8,10]),
        "minecraft:snow_golem"=>(&["snow_golem"],[64,64],[8,8,8,8]),
        _=>return None,
    };
    Some(HeadSpec{paths,base,face})
}
fn dimensions(bytes:&[u8])->Option<[i32;2]>{
    if bytes.get(..8)?!=b"\x89PNG\r\n\x1a\n"||bytes.get(12..16)?!=b"IHDR"{return None}
    let w=u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
    let h=u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
    (w>0&&h>0&&w<=4096&&h<=4096).then_some([w as i32,h as i32])
}
fn texture_icon(spec:HeadSpec,id:Identifier,tex:[i32;2])->Option<Icon>{
    if tex[0]%spec.base[0]!=0||tex[1]%spec.base[1]!=0{return None}
    let scale=tex[0]/spec.base[0];if scale<1||scale!=tex[1]/spec.base[1]{return None}
    let [x,y,w,h]=spec.face.map(|n|n*scale);
    if x<0||y<0||w<=0||h<=0||x+w>tex[0]||y+h>tex[1]{return None}
    Some(Icon::Texture{id,uv:[x as f32,y as f32],src:[w,h],tex})
}
static ICONS:LazyLock<Mutex<HashMap<String,Option<Icon>>>>=LazyLock::new(||Mutex::new(HashMap::new()));
pub(crate) fn mob_icon(host:&dyn ClientHost,kind:&str,budget:&mut usize)->Option<Icon>{
    let spec=head(kind)?;
    if let Some(cached)=ICONS.lock().unwrap_or_else(|e|e.into_inner()).get(kind).cloned(){return cached}
    if *budget==0||host.hook_budget_remaining().is_some_and(|ms|ms<30){return None}
    *budget-=1;
    let icon=spec.paths.iter().find_map(|path|{
        let id=Identifier::parse(&format!("minecraft:textures/entity/{path}.png")).ok()?;
        let bytes=host.resource(PackType::ClientResources,&id)?;
        texture_icon(spec,id,dimensions(&bytes)?)
    });
    ICONS.lock().unwrap_or_else(|e|e.into_inner()).insert(kind.to_owned(),icon.clone());icon
}
static KINDS:LazyLock<Mutex<HashMap<String,Option<u8>>>>=LazyLock::new(||Mutex::new(HashMap::new()));
pub(crate) fn group(host:&dyn ClientHost,id:u32,kind:&str)->Option<u8>{
    if kind=="minecraft:player"{return Some(1)}
    if kind=="minecraft:item"{return Some(3)}
    if matches!(kind,"minecraft:armor_stand"|"minecraft:marker"){return None}
    if let Some(v)=KINDS.lock().unwrap_or_else(|e|e.into_inner()).get(kind).copied(){return v}
    let entity=host.entity(id)?;
    let group=host.living(entity).map(|_|if host.entity_type_is_enemy(kind){0}else{2});
    let mut cache=KINDS.lock().unwrap_or_else(|e|e.into_inner());
    if cache.len()<512{cache.insert(kind.to_owned(),group);}
    group
}
pub(crate) fn clear(){ICONS.lock().unwrap_or_else(|e|e.into_inner()).clear();KINDS.lock().unwrap_or_else(|e|e.into_inner()).clear();}
pub(crate) fn push_icon(draws:&mut Vec<GuiDraw>,icon:&Icon,center:[f32;2],size:i32,color:u32){
    let x=(center[0]-size as f32/2.).round() as i32;
    let y=(center[1]-size as f32/2.).round() as i32;
    draws.push(GuiDraw::Fill{x0:x-1,y0:y-1,x1:x+size+1,y1:y+size+1,color:0xcc000000});
    match icon{
        Icon::Texture{id,uv,src,tex}=>draws.push(GuiDraw::Texture{id:id.clone(),x,y,w:size,h:size,uv:*uv,src:*src,tex:*tex,color:0xffffffff}),
    }
    draws.push(GuiDraw::Fill{x0:x-1,y0:y+size,x1:x+size+1,y1:y+size+1,color});
}
pub(crate) fn fits(center:[f32;2],rect:[f32;4],round:bool,half:f32)->bool{
    let [x,y,w,h]=rect;
    if center[0]<x+half||center[1]<y+half||center[0]>x+w-half||center[1]>y+h-half{return false}
    if round{
        let radius=w.min(h)/2.-half*1.414214;
        let dx=center[0]-(x+w/2.);let dy=center[1]-(y+h/2.);
        return radius>=0.&&dx*dx+dy*dy<=radius*radius
    }
    true
}
#[cfg(test)]
#[test]
fn exact_vanilla_paths_hd_uv_and_circle_clip(){
    let spec=head("minecraft:zombie").unwrap();
    assert!(head("example:zombie").is_none());
    let id=Identifier::parse("minecraft:textures/entity/zombie/zombie.png").unwrap();
    let icon=texture_icon(spec,id.clone(),[128,128]).unwrap();
    assert!(matches!(icon,Icon::Texture{uv:[16.,16.],src:[16,16],tex:[128,128],..}));
    assert!(texture_icon(spec,id,[128,64]).is_none());
    let mut png=b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
    png.extend_from_slice(&128u32.to_be_bytes());png.extend_from_slice(&128u32.to_be_bytes());
    assert_eq!(dimensions(&png),Some([128,128]));assert!(dimensions(&png[..18]).is_none());
    assert!(fits([50.,50.],[0.,0.,100.,100.],true,5.));
    assert!(!fits([4.,50.],[0.,0.,100.,100.],true,5.));
    assert!(!fits([6.,6.],[0.,0.,100.,100.],true,5.));
    let mut draws=Vec::new();
    let icon=texture_icon(spec,Identifier::parse("minecraft:textures/entity/zombie/zombie.png").unwrap(),[64,64]).unwrap();
    push_icon(&mut draws,&icon,[20.,20.],8,0xff55ff55);
    assert!(matches!(draws[1],GuiDraw::Texture{src:[8,8],..}));
}

use mod_api::{ConfigFileError,ConfigPath,DrawContext,Text};
const SPECIES:&[(&str,&str)]=&[
("player","玩家"),("zombie","僵尸"),("husk","尸壳"),("drowned","溺尸"),("skeleton","骷髅"),("stray","流浪者"),("bogged","沼骸"),("wither_skeleton","凋灵骷髅"),("creeper","苦力怕"),("enderman","末影人"),("villager","村民"),("zombie_villager","僵尸村民"),("witch","女巫"),("pillager","掠夺者"),("vindicator","卫道士"),("evoker","唤魔者"),("wandering_trader","流浪商人"),("pig","猪"),("cow","牛"),("mooshroom","哞菇"),("sheep","羊"),("chicken","鸡"),("spider","蜘蛛"),("cave_spider","洞穴蜘蛛"),("blaze","烈焰人"),("slime","史莱姆"),("iron_golem","铁傀儡"),("snow_golem","雪傀儡"),("horse","马"),("wolf","狼"),("cat","猫"),("rabbit","兔子"),("fox","狐狸"),("bat","蝙蝠"),("phantom","幻翼"),("warden","监守者"),("item","掉落物")];
#[derive(Clone,Debug)]pub(crate) struct Filter{pub(crate) surface_only:bool,groups:u8,types:HashMap<String,bool>}
impl Default for Filter{fn default()->Self{Self{surface_only:true,groups:7,types:HashMap::new()}}}
impl Filter{
 pub(crate) fn allows(&self,id:&str,group:u8)->bool{group<4&&self.groups&(1<<group)!=0&&self.species(id)}
 fn species(&self,id:&str)->bool{self.types.get(id).copied().unwrap_or(true)}
 fn encode(&self)->Vec<u8>{let mut s=format!("NCLR_RADAR1 {} {}\n",u8::from(self.surface_only),self.groups);let mut entries:Vec<_>=self.types.iter().collect();entries.sort_by_key(|(id,_)|*id);for(id,on)in entries{s.push_str(&format!("{} {}\n",u8::from(*on),id));}s.into_bytes()}
 fn decode(bytes:&[u8])->Option<Self>{if bytes.len()>80000{return None}let mut lines=std::str::from_utf8(bytes).ok()?.lines();let mut h=lines.next()?.split_whitespace();if h.next()? !="NCLR_RADAR1"{return None}let surface_only=match h.next()?{"1"=>true,"0"=>false,_=>return None};let groups=h.next()?.parse::<u8>().ok()?;if groups>15||h.next().is_some(){return None}
 let mut types=HashMap::new();for line in lines{let (on,id)=line.split_once(' ')?;if !valid_id(id)||types.len()>=512{return None}let on=match on{"1"=>true,"0"=>false,_=>return None};types.insert(id.into(),on);}Some(Self{surface_only,groups,types})}
}
fn valid_id(id:&str)->bool{id.len()<=128&&id.contains(':')&&Identifier::parse(id).is_ok()&&!id.chars().any(char::is_whitespace)}
static FILTER:LazyLock<Mutex<Option<Filter>>>=LazyLock::new(||Mutex::new(None));
static SEEN:LazyLock<Mutex<Vec<String>>>=LazyLock::new(||Mutex::new(Vec::new()));
fn path()->ConfigPath{ConfigPath::new("radar_filter_v1.cfg").expect("static path")}
pub(crate) fn filter(host:&dyn ClientHost)->Filter{let mut f=FILTER.lock().unwrap_or_else(|e|e.into_inner());if let Some(v)=f.as_ref(){return v.clone()}let v=match host.data_files().read(&path()){Ok(b)=>Filter::decode(&b),Err(ConfigFileError::NotFound)=>Some(Filter::default()),_=>None};if let Some(v)=v{*f=Some(v.clone());v}else{Filter::default()}}
pub(crate) fn remember(id:&str){if !valid_id(id){return}let mut s=SEEN.lock().unwrap_or_else(|e|e.into_inner());if s.len()<128&&!s.iter().any(|i|i==id){s.push(id.into());}}
pub(crate) fn on_surface(y:f64,height:Option<i32>)->bool{y.is_finite()&&height.is_some_and(|h|y>=h as f64-1.0)}
#[derive(Default)]struct Menu{open:bool,page:usize,error:bool}
static MENU:LazyLock<Mutex<Menu>>=LazyLock::new(||Mutex::new(Menu::default()));
pub(crate) fn open_menu(host:&dyn ClientHost){let _=filter(host);*MENU.lock().unwrap_or_else(|e|e.into_inner())=Menu{open:true,..Menu::default()}}
pub(crate) fn close_menu(){MENU.lock().unwrap_or_else(|e|e.into_inner()).open=false;}
pub(crate) fn menu_open()->bool{MENU.lock().unwrap_or_else(|e|e.into_inner()).open}
fn entries(f:&Filter)->Vec<(String,String)>{let mut list:Vec<_>=SPECIES.iter().map(|(id,label)|(format!("minecraft:{id}"),label.to_string())).collect();let mut other=SEEN.lock().unwrap_or_else(|e|e.into_inner()).clone();other.extend(f.types.keys().cloned());other.sort();other.dedup();for id in other{if !list.iter().any(|(i,_)|i==&id){let label=id.chars().take(22).collect();list.push((id,label));}}list}
fn layout(screen:[f32;2])->([f32;4],usize){let w=(screen[0]-12.).min(390.).max(120.);let h=(screen[1]-12.).min(240.).max(110.);([(screen[0]-w)/2.,(screen[1]-h)/2.,w,h],((h-85.)/20.).floor().max(1.)as usize)}
fn cell(r:[f32;4],i:usize,cols:usize,y:f32)->[f32;4]{let w=(r[2]-12.)/cols as f32;[r[0]+6.+w*(i%cols)as f32,r[1]+y+20.*(i/cols)as f32,w-3.,18.]}
fn hit(r:[f32;4],p:[f32;2])->bool{p[0]>=r[0]&&p[0]<r[0]+r[2]&&p[1]>=r[1]&&p[1]<r[1]+r[3]}
pub(crate) fn draw_menu(host:&dyn ClientHost,draw:&mut dyn DrawContext,screen:[f32;2]){if !menu_open(){return}let f=filter(host);let items=entries(&f);let(r,rows)=layout(screen);let mut m=MENU.lock().unwrap_or_else(|e|e.into_inner());let per=rows*2;let pages=items.len().div_ceil(per).max(1);m.page=m.page.min(pages-1);
 draw.fill([0.,0.,screen[0],screen[1]],0xbb000000);draw.fill(r,0xff182029);draw.text(if m.error{"生物雷达 · 保存失败"}else{"生物雷达 · 分类与种类"},[r[0]+6.,r[1]+5.],0xffffffff,true);
 let labels=[if f.surface_only{"仅地表"}else{"全部高度"},"敌对","玩家","友好","掉落物","总开关"];for(i,label)in labels.iter().enumerate(){let on=match i{0=>f.surface_only,5=>crate::cfg::cfg().mobs,_=>f.groups&(1<<(i-1))!=0};let _=draw.widget_button(cell(r,i,3,19.),&Text::literal(*label),true,on);}
 for(i,(id,label))in items.iter().skip(m.page*per).take(per).enumerate(){let on=f.species(id);let label=format!("{} {}",if on{"✓"}else{"×"},label);let _=draw.widget_button(cell(r,i,2,60.),&Text::literal(label),true,on);}
 let nav=[String::from("上一页"),format!("{}/{} 关闭",m.page+1,pages),String::from("下一页")];for(i,label)in nav.into_iter().enumerate(){let _=draw.widget_button(cell(r,i,3,r[3]-21.),&Text::literal(label),i==1||if i==0{m.page>0}else{m.page+1<pages},false);}
}
pub(crate) fn menu_click(host:&dyn ClientHost,screen:[f32;2],point:[f32;2],button:i32)->bool{if !menu_open(){return false}if button!=0{return true}let mut f=filter(host);let(r,rows)=layout(screen);let entries=entries(&f);let per=rows*2;let mut m=MENU.lock().unwrap_or_else(|e|e.into_inner());let pages=entries.len().div_ceil(per).max(1);m.page=m.page.min(pages-1);let mut changed=false;
 for i in 0..6{if hit(cell(r,i,3,19.),point){match i{0=>f.surface_only=!f.surface_only,5=>{let value=!crate::cfg::cfg().mobs;m.error=!crate::cfg::set_mobs(host,value);return true},_=>f.groups^=1<<(i-1)}changed=true;break}}
 if !changed{for(i,(id,_))in entries.iter().skip(m.page*per).take(per).enumerate(){if hit(cell(r,i,2,60.),point){let on=f.species(id);if on{if f.types.len()<512{f.types.insert(id.clone(),false);}}else{f.types.remove(id);}changed=true;break}}}
 if changed{let mut saved=FILTER.lock().unwrap_or_else(|e|e.into_inner());m.error=saved.is_none()||host.data_files().write(&path(),&f.encode()).is_err();if !m.error{*saved=Some(f);}return true}
 for i in 0..3{if hit(cell(r,i,3,r[3]-21.),point){match i{0=>m.page=m.page.saturating_sub(1),1=>m.open=false,_=>m.page=(m.page+1).min(pages-1)}break}}
 true
}
#[test]fn surface_and_individual_filters(){let mut f=Filter::default();assert!(f.allows("minecraft:zombie",0));assert!(!f.allows("minecraft:item",3));assert!(!on_surface(20.,Some(64)));assert!(!on_surface(65.,None));assert!(on_surface(63.,Some(64)));assert!(on_surface(90.,Some(64)));f.types.insert("minecraft:zombie".into(),false);let g=Filter::decode(&f.encode()).unwrap();assert!(!g.allows("minecraft:zombie",0));assert!(g.allows("minecraft:skeleton",0));}
#[test]fn menu_cells_fit_mobile_view(){for screen in [[320.,180.],[240.,135.],[860.,560.]]{let(r,rows)=layout(screen);let last=cell(r,rows*2-1,2,60.);let nav=cell(r,1,3,r[3]-21.);assert!(last[1]+last[3]<=nav[1]);assert!(r[0]>=0.&&r[1]>=0.&&r[0]+r[2]<=screen[0]&&r[1]+r[3]<=screen[1]);}}
