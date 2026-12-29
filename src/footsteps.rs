//! Original Xaero World Map advertises recent footsteps. This is an
//! independent bounded local implementation: real player positions only,
//! no terrain reads, network traffic, camera-derived route, or disk history.
use mod_api::{ClientHost,DrawContext,GuiDraw};
use std::{collections::{HashSet,VecDeque},sync::{LazyLock,Mutex}};
const LIFE_MS:u64=300_000;
const MAX_POINTS:usize=512;
const MAX_VISIBLE:usize=256;
const MIN_STEP2:f64=1.0;
#[derive(Clone,Debug)]struct Point{dim:String,pos:[f64;3],at:u64}
#[derive(Default)]struct History{archive:String,player:u128,points:VecDeque<Point>,last_clock:u64,paused:bool}
impl History{
 fn clear(&mut self){*self=Self::default();}
 fn prune(&mut self,now:u64){while self.points.front().is_some_and(|p|now.saturating_sub(p.at)>=LIFE_MS){self.points.pop_front();}}
 fn observe(&mut self,archive:&str,player:u128,dim:&str,pos:[f64;3],now:u64)->bool{
  if archive.is_empty()||dim.is_empty()||!pos.iter().all(|x|x.is_finite()&&x.abs()<=30_001_000.){self.paused=true;return false}
  if self.archive!=archive||self.player!=player||now<self.last_clock{self.clear();self.archive=archive.to_owned();self.player=player;}
  self.last_clock=now;self.paused=false;self.prune(now);
  // Stationary players and frame jitter do not build thousands of duplicate
  // points. An altitude change can be recorded even with the same X/Z.
  let same=self.points.back().is_some_and(|p|p.dim==dim&&
      (p.pos[0]-pos[0]).powi(2)+(p.pos[2]-pos[2]).powi(2)<MIN_STEP2&&(p.pos[1]-pos[1]).abs()<3.);
  if same{return false}
  self.points.push_back(Point{dim:dim.into(),pos,at:now});
  while self.points.len()>MAX_POINTS{self.points.pop_front();}
  true
 }
}
static HISTORY:LazyLock<Mutex<History>>=LazyLock::new(||Mutex::new(History::default()));
fn lock()->std::sync::MutexGuard<'static,History>{HISTORY.lock().unwrap_or_else(|e|e.into_inner())}
pub(crate) fn reset(){lock().clear();}
pub(crate) fn pause(){lock().paused=true;}
pub(crate) fn tick(host:&dyn ClientHost){
 // Do not keep a history when disabled or while disconnected.
 if !host.playing()||!crate::cfg::cfg().footsteps{reset();return}
 if crate::cfg::ticks()%5!=0{return}
 let Some(archive)=crate::map::confirmed_archive(host)else{pause();return};
 let Some(p)=host.local_player()else{pause();return};
 let Some(level)=p.level(host)else{pause();return};
 let Some(dim)=level.dimension().id(host)else{pause();return};if dim!=crate::profiles::recording_dim(host){pause();return}
 let Some(pos)=p.entity().position(host)else{pause();return};
 let _=lock().observe(&archive,p.uuid(),&dim,pos,host.millis());
}
fn matches_layer(mode:u8,y:i32,pos:[f64;3])->bool{
 // Surface is independent of altitude. Exact slices show nearby feet;
 // cave projection shows points whose actual floor is inside its Y band.
 let feet=pos[1].floor()as i32;
 match mode{0=>true,1=>feet.abs_diff(y)<=2,2=>{let floor=feet.saturating_sub(1);(y.saturating_sub(12)..=y.saturating_add(3)).contains(&floor)},_=>false}
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]struct Dot{x:i32,y:i32,alpha:u32}
fn dots(history:&History,archive:&str,dim:&str,layer:(u8,i32),now:u64,rect:[f32;4],circle:Option<([f32;2],f32)>,project:impl Fn([f64;3])->[f32;2])->Vec<Dot>{
 if history.paused||archive.is_empty()||history.archive!=archive{return vec![]}
 let [rx,ry,w,h]=rect;if ![rx,ry,w,h].into_iter().all(f32::is_finite)||w<4.||h<4.{return vec![]}
 let mut used=HashSet::new();let mut out=Vec::new();
 // Newest point wins in each 3px cell, so zooming out does not produce
 // repeated overdraw. Actual sampled points only: no fictitious line
 // connects a teleport or dimension change.
 for p in history.points.iter().rev(){
  if p.dim!=dim||now<p.at||now-p.at>=LIFE_MS||!matches_layer(layer.0,layer.1,p.pos){continue}
  let [sx,sy]=project(p.pos);if !sx.is_finite()||!sy.is_finite(){continue}
  let (x,y)=(sx.round()as i32,sy.round()as i32);let [px,py]=[x as f32,y as f32];
  if px<rx+2.||py<ry+2.||px>rx+w-2.||py>ry+h-2.{continue}
  if let Some(([cx,cy],r))=circle{if r<=2.||(px-cx).powi(2)+(py-cy).powi(2)>(r-2.).powi(2){continue}}
  if !used.insert((x.div_euclid(3),y.div_euclid(3))){continue}
  let age=now-p.at;let alpha=45+((LIFE_MS-age)*180/LIFE_MS)as u32;
  out.push(Dot{x,y,alpha});
  if out.len()>=MAX_VISIBLE{break}
 }
 out.reverse();out
}
pub(crate) fn draw(draw:&mut dyn DrawContext,archive:&str,dim:&str,layer:(u8,i32),now:u64,rect:[f32;4],circle:Option<([f32;2],f32)>,project:impl Fn([f64;3])->[f32;2]){
 let points=dots(&lock(),archive,dim,layer,now,rect,circle,project);
 if points.is_empty(){return}
 let mut batch=Vec::with_capacity(points.len()*2);
 for d in points{
  // A tiny dark outline remains legible on snow and light cave textures.
  batch.push(GuiDraw::Fill{x0:d.x-1,y0:d.y-1,x1:d.x+2,y1:d.y+2,color:((d.alpha*2/3)<<24)|0x14212a});
  batch.push(GuiDraw::Fill{x0:d.x,y0:d.y,x1:d.x+1,y1:d.y+1,color:(d.alpha<<24)|0x76e5ff});
 }
 let _=draw.gui_paint(&batch);
}
#[cfg(test)]mod tests{
 use super::*;
 #[test]fn actual_positions_not_stationary_or_nonfinite(){
  let mut h=History::default();
  assert!(h.observe("A",1,"over",[1.,64.,2.],100));
  assert!(!h.observe("A",1,"over",[1.1,64.,2.1],200));
  assert!(h.observe("A",1,"over",[2.2,64.,2.],300));
  assert!(!h.observe("A",1,"over",[f64::NAN,64.,2.],400));assert!(h.paused);
  assert_eq!(h.points.len(),2);
  assert!(h.observe("A",1,"nether",[2.,35.,2.],500));assert!(!h.paused);
  assert_eq!(h.points.len(),3);
 }
 #[test]fn bounded_time_archive_and_player_identity(){
  let mut h=History::default();
  for n in 0..MAX_POINTS+40{h.observe("A",1,"d",[n as f64*2.,64.,0.],n as u64*250);}
  assert_eq!(h.points.len(),MAX_POINTS);assert_eq!(h.points.front().unwrap().pos[0],80.);
  let t=h.last_clock+LIFE_MS;h.observe("A",1,"d",[0.,64.,0.],t);assert_eq!(h.points.len(),1);
  h.observe("B",1,"d",[1.,64.,0.],t+10);assert_eq!(h.points.len(),1);assert_eq!(h.archive,"B");
  h.observe("B",2,"d",[2.,64.,0.],t+20);assert_eq!(h.points.len(),1);
  h.observe("B",2,"d",[10.,64.,0.],3);assert_eq!(h.points.len(),1);
 }
 #[test]fn true_dimension_cave_and_render_clipping(){
  let mut h=History::default();let now=1000;
  h.observe("A",1,"over",[10.,64.,10.],0);
  h.observe("A",1,"over",[10.5,64.,12.],100);
  h.observe("A",1,"over",[20.,90.,20.],200);
  h.observe("A",1,"over",[4.,64.,4.],300);
  h.observe("A",1,"nether",[14.,64.,14.],400);
  let rect=[0.,0.,40.,40.];let p=|pos:[f64;3]|[pos[0]as f32,pos[2]as f32];
  let a=dots(&h,"A","over",(0,0),now,rect,None,p);assert_eq!(a.len(),4);
  assert_eq!(dots(&h,"B","over",(0,0),now,rect,None,p).len(),0);
  assert_eq!(dots(&h,"A","nether",(0,0),now,rect,None,p).len(),1);
  assert_eq!(dots(&h,"A","over",(1,64),now,rect,None,p).len(),3);
  assert_eq!(dots(&h,"A","over",(2,64),now,rect,Some(([20.,20.],12.)),p).len(),0);
  h.paused=true;assert!(dots(&h,"A","over",(0,0),now,rect,None,p).is_empty());
 }
 #[test]fn no_interpolation_through_teleports_and_output_has_a_firm_cap(){
  let mut h=History::default();h.observe("A",1,"d",[10.,64.,10.],0);h.observe("A",1,"d",[1000.,64.,10.],100);
  let p=|pos:[f64;3]|[pos[0]as f32,pos[2]as f32];
  assert!(dots(&h,"A","d",(0,0),100,[100.,0.,100.,40.],None,p).is_empty());
  h.clear();
  for n in 0..MAX_POINTS{h.observe("A",1,"d",[10.+(n%32)as f64*4.,64.,10.+(n/32)as f64*4.],n as u64*5);}
  let a=dots(&h,"A","d",(0,0),MAX_POINTS as u64*5,[0.,0.,256.,128.],None,p);
  assert_eq!(a.len(),MAX_VISIBLE);
 }
 #[test]fn zoomed_dots_deduplicate_newest_and_fade(){
  let mut h=History::default();h.observe("A",1,"d",[1.,64.,1.],0);h.observe("A",1,"d",[100.,64.,1.],1000);
  let out=dots(&h,"A","d",(0,0),1001,[0.,0.,100.,100.],None,|_|[10.,10.]);
  assert_eq!(out.len(),1);assert!(out[0].alpha>=224);
  let old=dots(&h,"A","d",(0,0),LIFE_MS,[0.,0.,100.,100.],None,|_|[10.,10.]);assert_eq!(old.len(),1);assert!(old[0].alpha<50);
 }
}
