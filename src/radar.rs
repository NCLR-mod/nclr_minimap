//! Live nearby-entity heads using the selected game's entity textures.
use std::collections::HashMap;
use std::sync::{LazyLock,Mutex};
use mod_api::{ClientHost,GuiDraw,Identifier,PackType};

// Texture paths are the actual vanilla renderer species definitions.
use mod_api::ModelPart;
#[derive(Clone,Debug)]struct Face{xy:[f32;4],uv:[f32;4],depth:f32}
#[derive(Clone)]struct Image{id:Identifier,tex:[i32;2]}
#[derive(Clone)]pub(crate) struct Icon{images:Vec<Image>,faces:Vec<Face>,bounds:[f32;4]}
fn model(kind:&str)->Option<(&'static str,&'static [&'static str])>{
    let v:(&str,&[&str])=match kind{
        "minecraft:pig"=>("minecraft:pig#main",&["pig/pig_temperate","pig/pig"]),
        "minecraft:cow"=>("minecraft:cow#main",&["cow/cow_temperate","cow/cow"]),
        "minecraft:mooshroom"=>("minecraft:mooshroom#main",&["cow/mooshroom_red","cow/red_mooshroom"]),
        "minecraft:sheep"=>("minecraft:sheep#main",&["sheep/sheep"]),
        "minecraft:chicken"=>("minecraft:chicken#main",&["chicken/chicken_temperate","chicken"]),
        "minecraft:rabbit"=>("minecraft:rabbit#main",&["rabbit/rabbit_brown"]),
        "minecraft:zombie_horse"=>("minecraft:zombie_horse#main",&["horse/horse_zombie"]),
        "minecraft:skeleton_horse"=>("minecraft:skeleton_horse#main",&["horse/horse_skeleton"]),
        "minecraft:giant"=>("minecraft:giant#main",&["zombie/zombie"]),
        "minecraft:horse"=>("minecraft:horse#main",&["horse/horse_brown"]),
        "minecraft:donkey"=>("minecraft:donkey#main",&["horse/donkey"]),
        "minecraft:mule"=>("minecraft:mule#main",&["horse/mule"]),
        "minecraft:llama"=>("minecraft:llama#main",&["llama/llama_creamy"]),
        "minecraft:trader_llama"=>("minecraft:trader_llama#main",&["llama/llama_creamy"]),
        "minecraft:goat"=>("minecraft:goat#main",&["goat/goat"]),
        "minecraft:panda"=>("minecraft:panda#main",&["panda/panda"]),
        "minecraft:polar_bear"=>("minecraft:polar_bear#main",&["bear/polarbear"]),
        "minecraft:fox"=>("minecraft:fox#main",&["fox/fox"]),
        "minecraft:wolf"=>("minecraft:wolf#main",&["wolf/wolf"]),
        "minecraft:cat"=>("minecraft:cat#main",&["cat/cat_tabby"]),
        "minecraft:ocelot"=>("minecraft:ocelot#main",&["cat/ocelot"]),
        "minecraft:parrot"=>("minecraft:parrot#main",&["parrot/parrot_red_blue"]),
        "minecraft:bee"=>("minecraft:bee#main",&["bee/bee"]),
        "minecraft:turtle"=>("minecraft:turtle#main",&["turtle/turtle"]),
        "minecraft:armadillo"=>("minecraft:armadillo#main",&["armadillo/armadillo"]),
        "minecraft:frog"=>("minecraft:frog#main",&["frog/frog_temperate"]),
        "minecraft:axolotl"=>("minecraft:axolotl#main",&["axolotl/axolotl_lucy"]),
        "minecraft:squid"=>("minecraft:squid#main",&["squid/squid"]),
        "minecraft:glow_squid"=>("minecraft:glow_squid#main",&["squid/glow_squid"]),
        "minecraft:tadpole"=>("minecraft:tadpole#main",&["tadpole/tadpole"]),
        "minecraft:cod"=>("minecraft:cod#main",&["fish/cod"]),
        "minecraft:salmon"=>("minecraft:salmon#main",&["fish/salmon"]),
        "minecraft:tropical_fish"=>("minecraft:tropical_fish_small#main",&["fish/tropical_a"]),
        "minecraft:pufferfish"=>("minecraft:pufferfish_big#main",&["fish/pufferfish"]),
        "minecraft:dolphin"=>("minecraft:dolphin#main",&["dolphin/dolphin"]),
        "minecraft:bat"=>("minecraft:bat#main",&["bat/bat"]),
        "minecraft:villager"=>("minecraft:villager#main",&["villager/villager"]),
        "minecraft:wandering_trader"=>("minecraft:wandering_trader#main",&["wandering_trader/wandering_trader","wandering_trader"]),
        "minecraft:iron_golem"=>("minecraft:iron_golem#main",&["iron_golem/iron_golem"]),
        "minecraft:snow_golem"=>("minecraft:snow_golem#main",&["snow_golem/snow_golem","snow_golem"]),
        "minecraft:copper_golem"=>("minecraft:copper_golem#main",&["copper_golem/copper_golem"]),
        "minecraft:zombie"=>("minecraft:zombie#main",&["zombie/zombie"]),
        "minecraft:husk"=>("minecraft:husk#main",&["zombie/husk"]),
        "minecraft:drowned"=>("minecraft:drowned#main",&["zombie/drowned"]),
        "minecraft:zombie_villager"=>("minecraft:zombie_villager#main",&["zombie_villager/zombie_villager"]),
        "minecraft:skeleton"=>("minecraft:skeleton#main",&["skeleton/skeleton"]),
        "minecraft:stray"=>("minecraft:stray#main",&["skeleton/stray"]),
        "minecraft:parched"=>("minecraft:parched#main",&["skeleton/parched"]),
        "minecraft:bogged"=>("minecraft:bogged#main",&["skeleton/bogged"]),
        "minecraft:wither_skeleton"=>("minecraft:wither_skeleton#main",&["skeleton/wither_skeleton"]),
        "minecraft:creeper"=>("minecraft:creeper#main",&["creeper/creeper"]),
        "minecraft:spider"=>("minecraft:spider#main",&["spider/spider"]),
        "minecraft:cave_spider"=>("minecraft:cave_spider#main",&["spider/cave_spider"]),
        "minecraft:enderman"=>("minecraft:enderman#main",&["enderman/enderman"]),
        "minecraft:endermite"=>("minecraft:endermite#main",&["endermite/endermite"]),
        "minecraft:silverfish"=>("minecraft:silverfish#main",&["silverfish/silverfish"]),
        "minecraft:slime"=>("minecraft:slime#main",&["slime/slime"]),
        "minecraft:magma_cube"=>("minecraft:magma_cube#main",&["slime/magmacube"]),
        "minecraft:witch"=>("minecraft:witch#main",&["witch/witch","witch"]),
        "minecraft:phantom"=>("minecraft:phantom#main",&["phantom/phantom"]),
        "minecraft:evoker"=>("minecraft:evoker#main",&["illager/evoker"]),
        "minecraft:illusioner"=>("minecraft:illusioner#main",&["illager/illusioner"]),
        "minecraft:allay"=>("minecraft:allay#main",&["allay/allay"]),
        "minecraft:creaking"=>("minecraft:creaking#main",&["creaking/creaking"]),
        "minecraft:camel"=>("minecraft:camel#main",&["camel/camel"]),
        "minecraft:happy_ghast"=>("minecraft:happy_ghast#main",&["ghast/happy_ghast"]),
        "minecraft:sniffer"=>("minecraft:sniffer#main",&["sniffer/sniffer"]),
        "minecraft:breeze"=>("minecraft:breeze#main",&["breeze/breeze"]),
        "minecraft:wither"=>("minecraft:wither#main",&["wither/wither"]),
        "minecraft:ravager"=>("minecraft:ravager#main",&["illager/ravager"]),
        "minecraft:vex"=>("minecraft:vex#main",&["illager/vex"]),
        "minecraft:shulker"=>("minecraft:shulker#main",&["shulker/shulker"]),
        "minecraft:guardian"=>("minecraft:guardian#main",&["guardian/guardian"]),
        "minecraft:elder_guardian"=>("minecraft:elder_guardian#main",&["guardian/guardian_elder"]),
        "minecraft:pillager"=>("minecraft:pillager#main",&["illager/pillager"]),
        "minecraft:vindicator"=>("minecraft:vindicator#main",&["illager/vindicator"]),
        "minecraft:piglin"=>("minecraft:piglin#main",&["piglin/piglin"]),
        "minecraft:piglin_brute"=>("minecraft:piglin_brute#main",&["piglin/piglin_brute"]),
        "minecraft:zombified_piglin"=>("minecraft:zombified_piglin#main",&["piglin/zombified_piglin"]),
        "minecraft:hoglin"=>("minecraft:hoglin#main",&["hoglin/hoglin"]),
        "minecraft:zoglin"=>("minecraft:zoglin#main",&["hoglin/zoglin"]),
        "minecraft:ghast"=>("minecraft:ghast#main",&["ghast/ghast"]),
        "minecraft:blaze"=>("minecraft:blaze#main",&["blaze/blaze"]),
        "minecraft:strider"=>("minecraft:strider#main",&["strider/strider"]),
        "minecraft:warden"=>("minecraft:warden#main",&["warden/warden"]),
        "minecraft:camel_husk"=>("minecraft:camel#main",&["camel/camel_husk"]),
        "minecraft:nautilus"=>("minecraft:nautilus#main",&["nautilus/nautilus"]),
        "minecraft:zombie_nautilus"=>("minecraft:zombie_nautilus#main",&["nautilus/zombie_nautilus"]),
        "minecraft:sulfur_cube"=>("minecraft:sulfur_cube#main",&["sulfur_cube/sulfur_cube_outer"]),
        _=>return None,
    };Some(v)
}
fn dimensions(bytes:&[u8])->Option<[i32;2]>{
    if bytes.get(..8)?!=b"\x89PNG\r\n\x1a\n"||bytes.get(12..16)?!=b"IHDR"{return None}
    let w=u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
    let h=u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
    (w>0&&h>0&&w<=4096&&h<=4096).then_some([w as i32,h as i32])
}
fn find_head(root:&ModelPart)->Option<(&ModelPart,&ModelPart)>{
    for name in ["head","head0","head_0","head_middle","skull","head1"]{
        if let Some(head)=root.get_child(name){return Some((root,head))}
    }
    for (_,child)in root.children(){if let Some(found)=find_head(child){return Some(found)}}
    None
}
fn rect(it:impl Iterator<Item=[f32;2]>)->Option<[f32;4]>{
 let(mut x0,mut y0,mut x1,mut y1)=(f32::INFINITY,f32::INFINITY,f32::NEG_INFINITY,f32::NEG_INFINITY);
 for [x,y] in it{if !x.is_finite()||!y.is_finite(){return None}x0=x0.min(x);y0=y0.min(y);x1=x1.max(x);y1=y1.max(y)}
 (x1>x0&&y1>y0).then_some([x0,y0,x1,y1])
}
fn faces(part:&ModelPart,offset:[f32;3],out:&mut Vec<Face>){
 if !part.visible||out.len()>=24{return}
 if !part.skip_draw{
    for poly in &part.polygons{
        if poly.normal[2]>-0.95{continue}
        let xy=rect(poly.vertices.iter().map(|v|[v.pos[0]+offset[0],v.pos[1]+offset[1]]));
        let uv=rect(poly.vertices.iter().map(|v|[v.u,v.v]));
        if let (Some(xy),Some(uv))=(xy,uv){
            if uv[0]<0.||uv[1]<0.||uv[2]>1.001||uv[3]>1.001{continue}
            let depth=poly.vertices.iter().map(|v|v.pos[2]).sum::<f32>()*0.25+offset[2];
            if depth.is_finite(){out.push(Face{xy,uv,depth});}
        }
    }
 }
 for (_,child)in part.children(){
    // Only exact axis-aligned front planes are representable by GUI blits.
    // Do not invent an angle or crop a side face as the mob's head.
    if child.x_rot.abs()>0.02||child.y_rot.abs()>0.02||child.z_rot.abs()>0.02{continue}
    faces(child,[offset[0]+child.x,offset[1]+child.y,offset[2]+child.z],out);
 }
}
fn model_faces(root:&ModelPart,kind:&str)->Option<(Vec<Face>,[f32;4])>{
 let mut f=Vec::new();
 if kind=="minecraft:magma_cube"{
    // Unlike slime, the original magma cube has eight stacked cube0..7
    // layers and an inside_cube core, not a single head. Use their actual UVs.
    faces(root,[0.;3],&mut f);
 }else if let Some((parent,head))=find_head(root){
    faces(head,[0.;3],&mut f);
    for (name,part) in parent.children(){if matches!(name,"hat"|"headwear"|"ear_left"|"ear_right"|"nose"|"beak"|"red_thing"){
        faces(part,[part.x-head.x,part.y-head.y,part.z-head.z],&mut f);
    }}
 }else if matches!(kind,"minecraft:slime"|"minecraft:magma_cube"|"minecraft:ghast"|"minecraft:blaze"|"minecraft:guardian"|"minecraft:elder_guardian"){
    // Vanilla cuboid creatures sometimes name the head cube 'body'/'cube'.
    for name in ["body","cube","head","main"]{if let Some(p)=root.get_child(name){faces(p,[0.;3],&mut f);if !f.is_empty(){break}}}
 }
 let bounds=rect(f.iter().flat_map(|v|[[v.xy[0],v.xy[1]],[v.xy[2],v.xy[3]]]))?;
 if f.len()>24||bounds[2]-bounds[0]>64.||bounds[3]-bounds[1]>64.{return None}
 f.sort_by(|a,b|b.depth.total_cmp(&a.depth));Some((f,bounds))
}
fn image(host:&dyn ClientHost,path:&str)->Option<Image>{
 let id=Identifier::parse(&format!("minecraft:textures/entity/{path}.png")).ok()?;
 let bytes=host.resource(PackType::ClientResources,&id)?;
 Some(Image{id,tex:dimensions(&bytes)?})
}
static ICONS:LazyLock<Mutex<HashMap<String,Option<Icon>>>>=LazyLock::new(||Mutex::new(HashMap::new()));
pub(crate) fn mob_icon(host:&dyn ClientHost,kind:&str,budget:&mut usize)->Option<Icon>{
 let (layer,paths)=model(kind)?;
 if let Some(cached)=ICONS.lock().unwrap_or_else(|e|e.into_inner()).get(kind).cloned(){return cached}
 if *budget==0||host.hook_budget_remaining().is_some_and(|ms|ms<35){return None}
 *budget-=1;
 let icon=(||{
    let root=host.bake_layer(layer)?;
    let (faces,bounds)=model_faces(&root,kind)?;
    let base=paths.iter().find_map(|path|image(host,path))?;
    let mut images=vec![base];
    let overlay=match kind{"minecraft:enderman"=>Some("enderman/enderman_eyes"),"minecraft:spider"|"minecraft:cave_spider"=>Some("spider/spider_eyes"),"minecraft:drowned"=>Some("zombie/drowned_outer_layer"),_=>None};
    if let Some(overlay)=overlay.and_then(|p|image(host,p)){images.push(overlay)}
    Some(Icon{images,faces,bounds})
 })();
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
pub(crate) fn push_icon(draws:&mut Vec<GuiDraw>,icon:&Icon,center:[f32;2],size:i32,_color:u32){
 let [x0,y0,x1,y1]=icon.bounds;
 let scale=size as f32/(x1-x0).max(y1-y0);
 let tx=center[0]-(x0+x1)*0.5*scale;let ty=center[1]-(y0+y1)*0.5*scale;
 // Actual front-facing model polygons determine both the crop and its size.
 // Only original game texture pixels, no hand-drawn faces or fake portraits.
 for image in &icon.images{for face in &icon.faces{
    let [a,b,c,d]=face.xy;let [u,v,u1,v1]=face.uv;
    let x=(a*scale+tx).round()as i32;let y=(b*scale+ty).round()as i32;
    let w=((c*scale+tx).round()as i32-x).max(1);let h=((d*scale+ty).round()as i32-y).max(1);
    let du=(u*image.tex[0]as f32).round()as i32;let dv=(v*image.tex[1]as f32).round()as i32;
    let sw=(u1*image.tex[0]as f32).round()as i32-du;let sh=(v1*image.tex[1]as f32).round()as i32-dv;
    if du<0||dv<0||sw<=0||sh<=0||du+sw>image.tex[0]||dv+sh>image.tex[1]{continue}
    draws.push(GuiDraw::Texture{id:image.id.clone(),x,y,w,h,uv:[du as f32,dv as f32],src:[sw,sh],tex:image.tex,color:0xffffffff});
 }}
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
#[test]fn actual_model_front_uv_and_original_texture(){
 use mod_api::{ModelPolygon,ModelVertex,PartPose};
 let v=|x,y,u,v|ModelVertex::new([x,y,-4.],u,v);
 let front=ModelPolygon::new([v(-4.,-8.,0.125,0.125),v(4.,-8.,0.25,0.125),v(4.,0.,0.25,0.25),v(-4.,0.,0.125,0.25)],[0.,0.,-1.]);
 let back=ModelPolygon::new(front.vertices,[0.,0.,1.]);
 let head=ModelPart::new(vec![front,back],vec![],PartPose::ZERO);
 let root=ModelPart::new(vec![],vec![("head".into(),head)],PartPose::ZERO);
 let(faces,bounds)=model_faces(&root,"minecraft:zombie").unwrap();assert_eq!(faces.len(),1);
 let icon=Icon{images:vec![Image{id:Identifier::parse("minecraft:textures/entity/zombie/zombie.png").unwrap(),tex:[128,128]}],faces,bounds};
 let mut draws=vec![];push_icon(&mut draws,&icon,[20.,20.],8,0xff55ff55);
 assert!(matches!(draws[0],GuiDraw::Texture{uv:[16.,16.],src:[16,16],w:8,h:8,..}));
 assert_eq!(model("minecraft:mooshroom").unwrap().1[0],"cow/mooshroom_red");
 assert_eq!(model("minecraft:witch").unwrap().1[0],"witch/witch");
 let cube=ModelPart::new(vec![front],vec![],PartPose::ZERO);
 let magma=ModelPart::new(vec![],vec![("cube0".into(),cube.clone()),("cube1".into(),cube)],PartPose::ZERO);
 let (faces,bounds)=model_faces(&magma,"minecraft:magma_cube").unwrap();
 assert_eq!(faces.len(),2);
 let (layer,paths)=model("minecraft:magma_cube").unwrap();assert_eq!(layer,"minecraft:magma_cube#main");assert_eq!(paths[0],"slime/magmacube");
 let icon=Icon{images:vec![Image{id:Identifier::parse("minecraft:textures/entity/slime/magmacube.png").unwrap(),tex:[64,32]}],faces,bounds};
 let mut magma_draws=vec![];push_icon(&mut magma_draws,&icon,[20.,20.],8,0xffffffff);
 assert_eq!(magma_draws.len(),2);assert!(magma_draws.iter().all(|d|matches!(d,GuiDraw::Texture{id,..} if id.to_string()=="minecraft:textures/entity/slime/magmacube.png")));
 assert!(model("other:zombie").is_none());assert!(model("minecraft:player").is_none());
 assert!(fits([50.,50.],[0.,0.,100.,100.],true,5.));assert!(!fits([6.,6.],[0.,0.,100.,100.],true,5.));
}
use mod_api::{ConfigFileError,ConfigPath,DrawContext,Text};
const SPECIES:&[(&str,&str)]=&[
("player","玩家"),("zombie","僵尸"),("husk","尸壳"),("drowned","溺尸"),("skeleton","骷髅"),("stray","流浪者"),("bogged","沼骸"),("wither_skeleton","凋灵骷髅"),("creeper","苦力怕"),("enderman","末影人"),("villager","村民"),("zombie_villager","僵尸村民"),("witch","女巫"),("pillager","掠夺者"),("vindicator","卫道士"),("evoker","唤魔者"),("wandering_trader","流浪商人"),("pig","猪"),("cow","牛"),("mooshroom","哞菇"),("sheep","羊"),("chicken","鸡"),("spider","蜘蛛"),("cave_spider","洞穴蜘蛛"),("blaze","烈焰人"),("slime","史莱姆"),("magma_cube","岩浆怪"),("iron_golem","铁傀儡"),("snow_golem","雪傀儡"),("horse","马"),("wolf","狼"),("cat","猫"),("rabbit","兔子"),("fox","狐狸"),("bat","蝙蝠"),("phantom","幻翼"),("warden","监守者"),("item","掉落物")];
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
