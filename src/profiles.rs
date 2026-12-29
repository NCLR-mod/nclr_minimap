//! Manual map sets: independent terrain and waypoint archives on the same
//! server address. Based on the publicly documented Xaero map-selection
//! behavior; no Xaero implementation or assets are used.
use std::sync::{LazyLock,Mutex};
use mod_api::{ClientHost,ConfigFiles,ConfigFileError,ConfigPath,DrawContext,Text};
use mod_api::client::widgets::{TextField,WidgetId,Widgets};
use crate::map;
const MAGIC:&[u8;8]=b"NCLRMPF1";
const MAX_PROFILES:usize=32;
const MAX_NAME:usize=30;
#[derive(Clone,Debug,PartialEq,Eq)]
struct Profile{id:u32,name:String}
#[derive(Clone,Debug,PartialEq,Eq)]
struct Catalog{active:u32,next:u32,manual:bool,profiles:Vec<Profile>}
impl Default for Catalog{fn default()->Self{Self{active:0,next:1,manual:false,profiles:vec![Profile{id:0,name:"默认地图".into()}]}}}
impl Catalog{
 fn profile(&self,id:u32)->Option<&Profile>{self.profiles.iter().find(|p|p.id==id)}
 fn choose(&mut self,id:u32)->Option<()>{self.profile(id)?;self.active=id;Some(())}
 fn unique(&self,name:&str,except:Option<u32>)->bool{!self.profiles.iter().any(|p|Some(p.id)!=except&&p.name.to_lowercase()==name.to_lowercase())}
 fn create(&mut self,name:&str)->Option<u32>{
  let name=valid_name(name)?;if self.profiles.len()>=MAX_PROFILES||!self.unique(&name,None){return None}
  let id=self.next;self.next=self.next.checked_add(1)?;self.profiles.push(Profile{id,name});self.active=id;self.manual=true;Some(id)
 }
 fn rename(&mut self,id:u32,name:&str)->Option<()>{let name=valid_name(name)?;if !self.unique(&name,Some(id)){return None}self.profiles.iter_mut().find(|p|p.id==id)?.name=name;Some(())}
}
fn valid_name(s:&str)->Option<String>{let name=s.trim();if name.is_empty()||name.chars().count()>MAX_NAME||name.chars().any(char::is_control){return None}Some(name.to_owned())}
fn key_for(base:&str,id:u32)->String{if id==0{base.to_owned()}else{format!("{base}_p{id:08x}")}}
fn path(base:&str)->Option<ConfigPath>{if base.is_empty(){return None}ConfigPath::new(&format!("mapprofiles_{:016x}.bin",map::fnv1a(base.as_bytes()))).ok()}
fn put(out:&mut Vec<u8>,s:&str)->Option<()>{let len=u16::try_from(s.len()).ok()?;out.extend_from_slice(&len.to_le_bytes());out.extend_from_slice(s.as_bytes());Some(())}
fn encode(base:&str,c:&Catalog)->Option<Vec<u8>>{
 let mut b=MAGIC.to_vec();put(&mut b,base)?;b.extend_from_slice(&c.active.to_le_bytes());b.extend_from_slice(&c.next.to_le_bytes());b.push(u8::from(c.manual));b.push(u8::try_from(c.profiles.len()).ok()?);
 for p in &c.profiles{b.extend_from_slice(&p.id.to_le_bytes());put(&mut b,&p.name)?;}Some(b)
}
struct Reader<'a>{b:&'a[u8],i:usize}
impl<'a> Reader<'a>{
 fn take(&mut self,n:usize)->Option<&'a[u8]>{let next=self.i.checked_add(n)?;let x=self.b.get(self.i..next)?;self.i=next;Some(x)}
 fn u8(&mut self)->Option<u8>{Some(self.take(1)?[0])}
 fn u32(&mut self)->Option<u32>{Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))}
 fn string(&mut self)->Option<String>{let n=u16::from_le_bytes(self.take(2)?.try_into().ok()?)as usize;Some(std::str::from_utf8(self.take(n)?).ok()?.to_owned())}
}
fn decode(base:&str,b:&[u8])->Option<Catalog>{
 if b.len()>8192{return None}let mut r=Reader{b,i:0};if r.take(8)?!=MAGIC||r.string()?!=base{return None}
 let active=r.u32()?;let next=r.u32()?;let manual=r.u8()?;let n=r.u8()?as usize;if n==0||n>MAX_PROFILES||manual>1||next==0{return None}
 let mut c=Catalog{active,next,manual:manual==1,profiles:Vec::new()};
 for _ in 0..n{let id=r.u32()?;let name=valid_name(&r.string()?)?;if id>=next||c.profile(id).is_some()||!c.unique(&name,None){return None}c.profiles.push(Profile{id,name});}
 if r.i!=b.len()||c.profile(0).is_none()||c.profile(active).is_none(){return None}Some(c)
}
fn read_catalog(files:&dyn ConfigFiles,base:&str)->Option<Catalog>{
 let p=path(base)?;match files.read(&p){Ok(b)=>decode(base,&b),Err(ConfigFileError::NotFound)=>Some(Catalog::default()),Err(_)=>None}
}
fn write_catalog(files:&dyn ConfigFiles,base:&str,c:&Catalog)->bool{
 let Some(p)=path(base)else{return false};let Some(b)=encode(base,c)else{return false};
 files.write(&p,&b).is_ok()
}
#[derive(Default)]
struct Loaded{base:String,catalog:Option<Catalog>,confirmed:bool,retry_after:u64}
static PROFILES:LazyLock<Mutex<Loaded>>=LazyLock::new(||Mutex::new(Loaded::default()));
fn lock<T>(m:&Mutex<T>)->std::sync::MutexGuard<'_,T>{m.lock().unwrap_or_else(|e|e.into_inner())}
fn loaded(host:&dyn ClientHost,base:&str)->Option<(Catalog,bool)>{
 let mut l=lock(&PROFILES);
 if base.is_empty(){*l=Loaded::default();return None}
 if l.base!=base{*l=Loaded{base:base.to_owned(),..Default::default()};}
 if l.catalog.is_none(){
  let now=host.millis();if now<l.retry_after{return None}
  if let Some(c)=read_catalog(host.data_files(),base){l.confirmed=!c.manual;l.catalog=Some(c)}else{l.retry_after=now.saturating_add(1000);return None}
 }
 Some((l.catalog.as_ref()?.clone(),l.confirmed))
}
pub(crate) fn effective_key(host:&dyn ClientHost,base:&str)->String{
 match loaded(host,base){Some((c,true))=>key_for(base,c.active),_=>String::new()}
}
pub(crate) fn needs_choice(host:&dyn ClientHost)->bool{
 let base=map::base_world_key(host);loaded(host,&base).is_some_and(|(c,confirmed)|c.manual&&!confirmed)
}
/// Level unload covers dimension/subworld changes as well as disconnects. A
/// manual profile is deliberately unconfirmed for the next level, so incoming
/// terrain cannot overwrite an existing map before the player chooses it.
pub(crate) fn invalidate(){let mut l=lock(&PROFILES);if l.catalog.as_ref().is_some_and(|c|c.manual){l.confirmed=false;}}

#[derive(Clone,Copy)]enum Action{Choose(u32),Create,Rename(u32),ToggleManual}
fn commit_selection(files:&dyn ConfigFiles,base:&str,before:&Catalog,action:Action,name:&str,prepare:impl FnOnce()->bool)->Result<Catalog,&'static str>{
 let mut next=before.clone();
 match action{
  Action::Choose(id)=>{next.choose(id).ok_or("地图不存在")?;}
  Action::Create=>{next.create(name).ok_or("名称为空、重复或已达到32个地图")?;}
  Action::Rename(id)=>{next.rename(id,name).ok_or("名称为空或重复")?;}
  Action::ToggleManual=>next.manual=!next.manual,
 }
 if next.active!=before.active&&!prepare(){return Err("旧地图尚未保存，已取消切换")}
 if &next!=before&&!write_catalog(files,base,&next){return Err("无法保存地图列表，已取消操作")}
 Ok(next)
}
fn apply(host:&dyn ClientHost,base:&str,action:Action,name:&str)->Result<(),&'static str>{
 if base.is_empty()||map::base_world_key(host)!=base{return Err("存档已切换，请重新打开")}
 let (before,confirmed)=loaded(host,base).ok_or("档案列表无法读取，旧记录保留")?;
 // Existing terrain is committed first, including every pending region. If
 // either write fails, selection and catalog remain unchanged.
 let next=commit_selection(host.data_files(),base,&before,action,name,||map::checkpoint_for_profile(host))?;
 let mut l=lock(&PROFILES);if l.base!=base{return Err("存档已经切换")}
 let changed=next.active!=before.active;
 l.catalog=Some(next);l.confirmed=confirmed||!matches!(action,Action::Rename(_));drop(l);
 if changed{crate::footsteps::reset();}Ok(())
}

struct Modal{base:String,selected:u32,scroll:usize,widgets:Widgets,field:WidgetId,field_rect:[f32;4],error:String}
static UI:Mutex<Option<Modal>>=Mutex::new(None);
fn modal_rect(screen:[f32;2])->[f32;4]{let w=(screen[0]-12.).clamp(1.,338.);let h=(screen[1]-12.).clamp(1.,254.);[(screen[0]-w)*0.5,(screen[1]-h)*0.5,w,h]}
fn field_rect(s:[f32;2])->[f32;4]{let[x,y,w,h]=modal_rect(s);[x+8.,y+h-71.,(w-16.).max(1.),20.]}
fn rows(s:[f32;2])->usize{((modal_rect(s)[3]-113.)/20.).floor().clamp(1.,6.)as usize}
fn row_rect(s:[f32;2],slot:usize)->[f32;4]{let[x,y,w,_]=modal_rect(s);[x+8.,y+37.+slot as f32*20.,(w-16.).max(1.),19.]}
fn buttons(s:[f32;2])->[[f32;4];7]{let[x,y,w,h]=modal_rect(s);let bw=((w-28.)/3.).max(1.);[
 [x+8.,y+h-44.,bw,19.],[x+12.+bw,y+h-44.,bw,19.],[x+16.+2.*bw,y+h-44.,bw,19.],
 [x+8.,y+h-22.,bw,18.],[x+12.+bw,y+h-22.,bw,18.],[x+16.+2.*bw,y+h-22.,bw,18.],
 [x+w-26.,y+4.,20.,18.],
]}
fn hit(r:[f32;4],p:[f32;2])->bool{p[0]>=r[0]&&p[0]<=r[0]+r[2]&&p[1]>=r[1]&&p[1]<=r[1]+r[3]}
fn widgets(s:[f32;2],value:&str)->(Widgets,WidgetId,[f32;4]){let r=field_rect(s);let mut w=Widgets::new();let f=w.add_text_field(TextField::new(r,MAX_NAME));if let Some(t)=w.text_field_mut(f){t.set_value(value);t.message="地图名称".into();t.suggestion=Some("输入新地图名称 / 重命名".into());}(w,f,r)}
pub(crate) fn is_open()->bool{lock(&UI).is_some()}
pub(crate) fn close(host:&dyn ClientHost){if let Some(mut m)=lock(&UI).take(){m.widgets.set_focus(host,None);}}
pub(crate) fn open(host:&dyn ClientHost,s:[f32;2]){
 close(host);let base=map::base_world_key(host);let catalog=loaded(host,&base).map(|(c,_)|c);let selected=catalog.as_ref().map_or(0,|c|c.active);let value=catalog.as_ref().and_then(|c|c.profile(selected)).map_or("",|p|p.name.as_str());let(w,field,field_rect)=widgets(s,value);let scroll=catalog.as_ref().and_then(|c|c.profiles.iter().position(|p|p.id==selected)).map_or(0,|i|i.saturating_sub(rows(s)-1));
 *lock(&UI)=Some(Modal{base,selected,scroll,widgets:w,field,field_rect,error:String::new()});
}
fn resize(host:&dyn ClientHost,m:&mut Modal,s:[f32;2]){let rect=field_rect(s);if rect!=m.field_rect{let value=m.widgets.text_field(m.field).map(|f|f.value().to_owned()).unwrap_or_default();m.widgets.set_focus(host,None);let(w,f,r)=widgets(s,&value);m.widgets=w;m.field=f;m.field_rect=r;}}
fn short_label(s:&str)->String{s.chars().take(24).collect()}
pub(crate) fn draw(host:&dyn ClientHost,draw:&mut dyn DrawContext,screen:[f32;2],mouse:[f32;2]){
 if !is_open(){return}let base=map::base_world_key(host);let c=loaded(host,&base);let mut ui=lock(&UI);let Some(m)=ui.as_mut()else{return};
 if m.base!=base{m.widgets.set_focus(host,None);*ui=None;return}resize(host,m,screen);
 let r=modal_rect(screen);let[x,y,w,h]=r;draw.fill([0.,0.,screen[0],screen[1]],0xB0000000);draw.fill(r,0xF41A2028);draw.text("地图档案 · 手动选择",[x+8.,y+8.],0xFFFFFFFF,true);
 let b=buttons(screen);let _=draw.widget_button(b[6],&Text::literal("×"),true,false);
 if let Some((catalog,confirmed))=c{
  let active=catalog.profile(catalog.active).map_or("?",|p|p.name.as_str());let label=format!("当前: {}{}",short_label(active),if confirmed{""}else{"（待确认）"});draw.text(&label,[x+8.,y+24.],0xFFFFD24A,false);
  m.scroll=m.scroll.min(catalog.profiles.len().saturating_sub(rows(screen)));
  for (slot,p) in catalog.profiles.iter().skip(m.scroll).take(rows(screen)).enumerate(){let title=format!("{}{}",if p.id==catalog.active{"✓ "}else{"  "},short_label(&p.name));let _=draw.widget_button(row_rect(screen,slot),&Text::literal(title),true,m.selected==p.id);}
  for(i,title)in ["使用地图","新建并使用","重命名","上一页","下一页",if catalog.manual{"每次确认"}else{"自动沿用"}].into_iter().enumerate(){let _=draw.widget_button(b[i],&Text::literal(title),true,false);}
  let _=m.widgets.draw(draw,host,mouse);
 }else{draw.text(if base.is_empty(){"未识别到独立存档/服务器"}else{"地图列表读取失败，原记录保留"},[x+8.,y+36.],0xFFFFD24A,true);}
 if !m.error.is_empty(){draw.fill([x+6.,y+h-91.,w-12.,16.],0xEA110000);draw.text(&short_label(&m.error),[x+8.,y+h-88.],0xFFFF7777,true);}
}
pub(crate) fn mouse_pressed(host:&dyn ClientHost,s:[f32;2],point:[f32;2],button:i32,mods:u32)->bool{
 if !is_open(){return false}let base=map::base_world_key(host);let c=loaded(host,&base);let mut ui=lock(&UI);let Some(m)=ui.as_mut()else{return false};
 if m.base!=base{m.widgets.set_focus(host,None);*ui=None;return true}
 if button!=0{return true}resize(host,m,s);let b=buttons(s);
 if hit(b[6],point){m.widgets.set_focus(host,None);*ui=None;return true}
 let Some((catalog,_))=c else{return true};
 for(slot,p)in catalog.profiles.iter().skip(m.scroll).take(rows(s)).enumerate(){if hit(row_rect(s,slot),point){m.selected=p.id;m.error.clear();if let Some(t)=m.widgets.text_field_mut(m.field){t.set_value(&p.name);}return true}}
 if hit(b[3],point){m.scroll=m.scroll.saturating_sub(rows(s));return true}
 if hit(b[4],point){m.scroll=(m.scroll+rows(s)).min(catalog.profiles.len().saturating_sub(rows(s)));return true}
 let action=if hit(b[0],point){Some(Action::Choose(m.selected))}else if hit(b[1],point){Some(Action::Create)}else if hit(b[2],point){Some(Action::Rename(m.selected))}else if hit(b[5],point){Some(Action::ToggleManual)}else{None};
 if let Some(action)=action{
  let name=m.widgets.text_field(m.field).map(|t|t.value().to_owned()).unwrap_or_default();drop(ui);
  let result=apply(host,&base,action,&name);match result{Ok(())=>close(host),Err(e)=>{if let Some(m)=lock(&UI).as_mut(){m.error=e.into();}}}return true
 }
 let _=m.widgets.mouse_pressed(host,point,button,mods);true
}
pub(crate) fn mouse_released(button:i32)->bool{if let Some(m)=lock(&UI).as_mut(){let _=m.widgets.mouse_released(button);true}else{false}}
pub(crate) fn mouse_dragged(host:&dyn ClientHost,p:[f32;2],button:i32)->bool{if let Some(m)=lock(&UI).as_mut(){let _=m.widgets.mouse_dragged(host,p,button);true}else{false}}
pub(crate) fn scroll(s:[f32;2],delta:f64)->bool{if let Some(m)=lock(&UI).as_mut(){let _=s;m.scroll=(m.scroll as i64-delta.signum()as i64).clamp(0,MAX_PROFILES as i64)as usize;true}else{false}}
pub(crate) fn key(host:&dyn ClientHost,key:&str,mods:u32)->bool{if !is_open(){return false}if key=="key.keyboard.escape"{close(host);return true}if let Some(m)=lock(&UI).as_mut(){let _=m.widgets.key_pressed(host,key,mods);}true}
pub(crate) fn char_typed(host:&dyn ClientHost,c:char)->bool{if let Some(m)=lock(&UI).as_mut(){let _=m.widgets.char_typed(host,c);true}else{false}}

#[cfg(test)]mod tests{
 use super::*;
 #[test]fn profile_ids_are_stable_non_destructive_and_world_bound(){let base="sp_long_world_0123";let mut c=Catalog::default();assert_eq!(key_for(base,c.active),base);let first=c.create("大厅").unwrap();assert!(c.manual);let second=c.create("生存").unwrap();assert_ne!(key_for(base,first),key_for(base,second));assert_ne!(key_for(base,first),key_for("sp_other_0123",first));let key=key_for(base,first);c.rename(first,"新大厅").unwrap();assert_eq!(key_for(base,first),key);assert!(c.create("新大厅").is_none());assert!(c.rename(second,"新大厅").is_none());let b=encode(base,&c).unwrap();assert_eq!(decode(base,&b),Some(c));assert!(decode("different",&b).is_none());assert!(decode(base,&b[..b.len()-1]).is_none());}
 #[test]fn profile_names_cannot_escape_paths_or_overflow(){let mut c=Catalog::default();let id=c.create("../../大厅").unwrap();assert_eq!(key_for("mp_1234",id),"mp_1234_p00000001");assert!(c.create("a\nb").is_none());for n in 2..MAX_PROFILES{c.create(&format!("地图 {n}")).unwrap();}assert!(c.create("超量").is_none());assert_eq!(c.profiles.len(),MAX_PROFILES);}
 #[derive(Default)]struct Files{data:std::cell::RefCell<std::collections::HashMap<String,Vec<u8>>>,fail:std::cell::Cell<bool>}
 impl ConfigFiles for Files{
  fn read(&self,p:&ConfigPath)->Result<Vec<u8>,ConfigFileError>{self.data.borrow().get(&String::from(p)).cloned().ok_or(ConfigFileError::NotFound)}
  fn write(&self,p:&ConfigPath,b:&[u8])->Result<(),ConfigFileError>{if self.fail.get(){return Err(ConfigFileError::Io("disk full".into()))}self.data.borrow_mut().insert(String::from(p),b.to_vec());Ok(())}
  fn list(&self,_:&ConfigPath,_:Option<&str>,_:u32)->Result<Vec<mod_api::ConfigEntry>,ConfigFileError>{Ok(vec![])}
  fn stat(&self,_:&ConfigPath)->Result<Option<mod_api::ConfigStat>,ConfigFileError>{Ok(None)}
  fn delete(&self,_:&ConfigPath)->Result<(),ConfigFileError>{panic!("must not delete profile archives")}
 }
 #[test]fn catalog_switch_is_blocked_by_failed_checkpoint_or_catalog_write(){
  let f=Files::default();let base="mp_a123";let c=Catalog::default();assert!(write_catalog(&f,base,&c));let path=path(base).unwrap();let original=f.read(&path).unwrap();
  assert!(commit_selection(&f,base,&c,Action::Create,"Lobby",||false).is_err());assert_eq!(f.read(&path).unwrap(),original);
  let prepared=std::cell::Cell::new(false);f.fail.set(true);assert!(commit_selection(&f,base,&c,Action::Create,"Lobby",||{prepared.set(true);true}).is_err());assert!(prepared.get());assert_eq!(f.read(&path).unwrap(),original);
  f.fail.set(false);let next=commit_selection(&f,base,&c,Action::Create,"Lobby",||true).unwrap();assert_eq!(read_catalog(&f,base),Some(next.clone()));assert!(next.manual);assert_eq!(key_for(base,0),base);
  assert_eq!(read_catalog(&f,"mp_b456"),Some(Catalog::default()));f.write(&path,b"corrupt").unwrap();assert_eq!(read_catalog(&f,base),None);assert_eq!(f.read(&path).unwrap(),b"corrupt");
 }
 #[test]fn popup_layout_keeps_all_controls_within_mobile_view(){for s in [[240.,180.],[320.,240.],[480.,270.],[1024.,768.]]{let r=modal_rect(s);for b in buttons(s).into_iter().chain([field_rect(s),row_rect(s,rows(s)-1)]){assert!(b[0]>=r[0]&&b[1]>=r[1]&&b[0]+b[2]<=r[0]+r[2]+0.01&&b[1]+b[3]<=r[1]+r[3]+0.01,"{s:?} {r:?} {b:?}");}assert!(row_rect(s,rows(s)-1)[1]+19.<=field_rect(s)[1]);}}

}
