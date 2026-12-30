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
