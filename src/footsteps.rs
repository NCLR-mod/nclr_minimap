//! Original Xaero World Map advertises recent footsteps. This is an
//! independent bounded local implementation: real player positions only,
//! no terrain reads, network traffic, camera-derived route, or disk history.
use mod_api::{ClientHost,DrawContext,GuiDraw};
use mod_api::client::hud_layout::GuiVertex;
use std::{collections::VecDeque,sync::{LazyLock,Mutex}};
const LIFE_MS:u64=300_000;
const MAX_POINTS:usize=512;
const MAX_VISIBLE:usize=256;
const MIN_STEP2:f64=1.0;
#[derive(Clone,Debug)]struct Point{dim:String,pos:[f64;3],at:u64,break_before:bool}
#[derive(Default)]struct History{archive:String,player:u128,points:VecDeque<Point>,last_clock:u64,paused:bool}
impl History{
 fn clear(&mut self){*self=Self::default();}
 fn prune(&mut self,now:u64){while self.points.front().is_some_and(|p|now.saturating_sub(p.at)>=LIFE_MS){self.points.pop_front();}}
 /// Bound the length of the actual continuous route, not its radial
 /// distance from the player or the number of samples. Trim inside the
 /// oldest retained segment so zoom and diagonal travel cannot extend it.
 fn trim_distance(&mut self,limit:f64){
  if !limit.is_finite()||limit<=0.{self.points.clear();return}
  let mut remaining=limit;
  for n in (1..self.points.len()).rev(){
   let a=&self.points[n-1];let b=&self.points[n];
   if b.break_before||a.dim!=b.dim{
    self.points.drain(..n);
    if let Some(first)=self.points.front_mut(){first.break_before=true;}
    return
   }
   let len=distance(a.pos,b.pos);
   if len>remaining&&len>0.{
    if remaining<=0.{
     self.points.drain(..n);
    }else{
     let t=1.-remaining/len;
     let mut first=a.clone();
     first.pos=std::array::from_fn(|i|a.pos[i]+(b.pos[i]-a.pos[i])*t);
     first.at=a.at.saturating_add((b.at.saturating_sub(a.at)as f64*t).round()as u64);
     first.break_before=true;
     self.points[n-1]=first;
     self.points.drain(..n-1);
    }
    if let Some(first)=self.points.front_mut(){first.break_before=true;}
    return
   }
   remaining=(remaining-len).max(0.);
  }
  if let Some(first)=self.points.front_mut(){first.break_before=true;}
 }
 fn observe(&mut self,archive:&str,player:u128,dim:&str,pos:[f64;3],now:u64)->bool{
  if archive.is_empty()||dim.is_empty()||!pos.iter().all(|x|x.is_finite()&&x.abs()<=30_001_000.){self.paused=true;return false}
  if self.archive!=archive||self.player!=player||now<self.last_clock{self.clear();self.archive=archive.to_owned();self.player=player;}
  let was_paused=self.paused;self.last_clock=now;self.paused=false;self.prune(now);
  // Stationary players and frame jitter do not build thousands of duplicate
  // points. An altitude change can be recorded even with the same X/Z.
  let same=self.points.back().is_some_and(|p|p.dim==dim&&
      (p.pos[0]-pos[0]).powi(2)+(p.pos[2]-pos[2]).powi(2)<MIN_STEP2&&(p.pos[1]-pos[1]).abs()<3.);
  if same&&!was_paused{return false}
  let break_before=was_paused||self.points.back().is_none_or(|p|p.dim!=dim||
    (p.pos[0]-pos[0]).powi(2)+(p.pos[2]-pos[2]).powi(2)+(p.pos[1]-pos[1]).powi(2)>32.*32.);
  self.points.push_back(Point{dim:dim.into(),pos,at:now,break_before});
  while self.points.len()>MAX_POINTS{self.points.pop_front();}
  true
 }
}
fn distance(a:[f64;3],b:[f64;3])->f64{(0..3).map(|i|(a[i]-b[i]).powi(2)).sum::<f64>().sqrt()}
static HISTORY:LazyLock<Mutex<History>>=LazyLock::new(||Mutex::new(History::default()));
fn lock()->std::sync::MutexGuard<'static,History>{HISTORY.lock().unwrap_or_else(|e|e.into_inner())}
pub(crate) fn reset(){lock().clear();}
pub(crate) fn pause(){lock().paused=true;}
pub(crate) fn tick(host:&dyn ClientHost){
 // Do not keep a history when disabled or while disconnected.
 if !crate::cfg::cfg().footsteps{reset();return}
 if !host.playing(){if crate::map::is_open(host){pause();}else{reset();}return}
 if crate::cfg::ticks()%5!=0{return}
 let Some(archive)=crate::map::confirmed_archive(host)else{pause();return};
 let Some(p)=host.local_player()else{pause();return};
 let Some(level)=p.level(host)else{pause();return};
 let Some(dim)=level.dimension().id(host)else{pause();return};if dim!=crate::profiles::recording_dim(host){pause();return}
 let Some(pos)=p.entity().position(host)else{pause();return};
 let limit=crate::cfg::footstep_length(crate::cfg::cfg());
 let mut h=lock();let _=h.observe(&archive,p.uuid(),&dim,pos,host.millis());
 h.trim_distance(limit);
}
fn matches_layer(mode:u8,y:i32,pos:[f64;3])->bool{
 // Surface is independent of altitude. Exact slices show nearby feet;
 // cave projection shows points whose actual floor is inside its Y band.
 let feet=pos[1].floor()as i32;
 match mode{0=>true,1=>feet.abs_diff(y)<=2,2=>{let floor=feet.saturating_sub(1);(y.saturating_sub(12)..=y.saturating_add(3)).contains(&floor)},_=>false}
}
#[derive(Clone,Copy,Debug,PartialEq)]struct Segment{a:[f32;2],b:[f32;2]}
fn clip(a:[f32;2],b:[f32;2],rect:[f32;4],circle:Option<([f32;2],f32)>)->Option<Segment>{
 if !a.into_iter().chain(b).all(f32::is_finite){return None}
 let [x,y,w,h]=rect;let margin=1.5;let d=[b[0]-a[0],b[1]-a[1]];let mut lo=0f32;let mut hi=1f32;
 for (p,q) in [(-d[0],a[0]-x-margin),(d[0],x+w-margin-a[0]),(-d[1],a[1]-y-margin),(d[1],y+h-margin-a[1])]{
  if p.abs()<1e-6{if q<0.{return None}}else{let t=q/p;if p<0.{lo=lo.max(t)}else{hi=hi.min(t)}if lo>hi{return None}}
 }
 if let Some((c,r))=circle{let r=r-margin;let f=[a[0]-c[0],a[1]-c[1]];let aa=d[0]*d[0]+d[1]*d[1];if r<=0.||aa<1e-6{return None}
 let bb=2.*(f[0]*d[0]+f[1]*d[1]);let cc=f[0]*f[0]+f[1]*f[1]-r*r;let disc=bb*bb-4.*aa*cc;if disc<0.{return None}
 lo=lo.max((-bb-disc.sqrt())/(2.*aa));hi=hi.min((-bb+disc.sqrt())/(2.*aa));if lo>hi{return None}
 }
 let a2=[a[0]+d[0]*lo,a[1]+d[1]*lo];let b2=[a[0]+d[0]*hi,a[1]+d[1]*hi];
 (((a2[0]-b2[0]).powi(2)+(a2[1]-b2[1]).powi(2))>=0.0025).then_some(Segment{a:a2,b:b2})
}
fn segments(history:&History,archive:&str,dim:&str,layer:(u8,i32),now:u64,rect:[f32;4],circle:Option<([f32;2],f32)>,project:impl Fn([f64;3])->[f32;2])->Vec<Segment>{
 if history.paused||archive.is_empty()||history.archive!=archive{return vec![]}
 if !rect.into_iter().all(f32::is_finite)||rect[2]<4.||rect[3]<4.{return vec![]}
 let mut out=Vec::new();for n in (1..history.points.len()).rev(){let a=&history.points[n-1];let b=&history.points[n];
 if b.break_before||a.dim!=dim||b.dim!=dim||now<a.at||now<b.at||now-a.at>=LIFE_MS||!matches_layer(layer.0,layer.1,a.pos)||!matches_layer(layer.0,layer.1,b.pos){continue}
 if let Some(s)=clip(project(a.pos),project(b.pos),rect,circle){out.push(s);if out.len()>=MAX_VISIBLE{break}}
 }out.reverse();out
}
pub(crate) fn draw(draw:&mut dyn DrawContext,archive:&str,dim:&str,layer:(u8,i32),now:u64,rect:[f32;4],circle:Option<([f32;2],f32)>,project:impl Fn([f64;3])->[f32;2]){
 let limit=crate::cfg::footstep_length(crate::cfg::cfg());
 let segments={let mut h=lock();h.prune(now);h.trim_distance(limit);segments(&h,archive,dim,layer,now,rect,circle,project)};
 if segments.is_empty(){return}
 let mut triangles=Vec::with_capacity(segments.len()*2);
 for s in segments{let dx=s.b[0]-s.a[0];let dy=s.b[1]-s.a[1];let len=(dx*dx+dy*dy).sqrt();let n=[-dy/len*0.85,dx/len*0.85];
 let v=|p:[f32;2],sign:f32|GuiVertex{pos:[p[0]+sign*n[0],p[1]+sign*n[1]],argb:0xffffffff};
 let [a,b,c,d]=[v(s.a,1.),v(s.a,-1.),v(s.b,-1.),v(s.b,1.)];triangles.push([a,b,c]);triangles.push([a,c,d]);}
 let _=draw.gui_paint(&[GuiDraw::Triangles(triangles)]);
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
 #[test]fn continuous_white_path_and_clipping(){
 let mut h=History::default();let p=|pos:[f64;3]|[pos[0] as f32,pos[2] as f32];
 for i in 0..4{h.observe("A",1,"over",[10.+i as f64*4.,64.,10.],i*100);}
 let all=segments(&h,"A","over",(0,0),500,[0.,0.,40.,40.],None,p);assert_eq!(all.len(),3);assert_eq!(all[0].b,all[1].a);
 assert_eq!(segments(&h,"B","over",(0,0),500,[0.,0.,40.,40.],None,p).len(),0);
 assert_eq!(segments(&h,"A","over",(1,90),500,[0.,0.,40.,40.],None,p).len(),0);
 let clipped=clip([0.,20.],[40.,20.],[0.,0.,40.,40.],Some(([20.,20.],10.))).unwrap();assert_eq!(clipped.a,[11.5,20.]);assert_eq!(clipped.b,[28.5,20.]);
 h.observe("A",1,"over",[1000.,64.,10.],600);
 assert!(segments(&h,"A","over",(0,0),700,[100.,0.,100.,40.],None,p).is_empty());
 h.observe("A",1,"nether",[12.,64.,10.],800);
 assert!(segments(&h,"A","nether",(0,0),900,[0.,0.,40.,40.],None,p).is_empty());
 h.paused=true;assert!(segments(&h,"A","over",(0,0),900,[0.,0.,40.,40.],None,p).is_empty());
 }
 #[test]fn travelled_distance_trims_at_exact_tail_even_after_turns(){
  let mut h=History::default();
  for (i,pos) in [[0.,64.,0.],[20.,64.,0.],[20.,64.,20.],[0.,64.,20.]].into_iter().enumerate(){h.observe("A",1,"d",pos,i as u64*10);}
  h.trim_distance(35.);
  assert_eq!(h.points.len(),3);assert_eq!(h.points.front().unwrap().pos,[20.,64.,5.]);
  let total=(1..h.points.len()).map(|i|distance(h.points[i-1].pos,h.points[i].pos)).sum::<f64>();assert!((total-35.).abs()<1e-8);
  // A new portal/teleport never leaves a disconnected old route.
  h.observe("A",1,"d",[500.,64.,20.],40);h.trim_distance(128.);assert_eq!(h.points.len(),1);
  h.observe("A",1,"d",[510.,64.,20.],50);h.trim_distance(5.);assert_eq!(h.points.front().unwrap().pos,[505.,64.,20.]);
  h.observe("A",1,"nether",[4.,64.,4.],60);h.trim_distance(128.);assert_eq!(h.points.len(),1);
  h.prune(60+LIFE_MS);assert!(h.points.is_empty());
 }
 #[test]fn bounded_segments(){let mut h=History::default();for i in 0..MAX_POINTS{h.observe("A",1,"d",[i as f64*2.,64.,10.],i as u64*5);}
 let p=|pos:[f64;3]|[pos[0] as f32,pos[2] as f32];let a=segments(&h,"A","d",(0,0),3000,[0.,0.,2000.,40.],None,p);assert_eq!(a.len(),MAX_VISIBLE);}
}
