//! Coordinate editor math and actual client-observed dimension scales.
//! Xaero exposes optional automatic X/Z dimension conversion in the waypoint
//! add/edit screen. Never infer a custom dimension's scale or terrain height.
use std::collections::HashMap;
use std::sync::{LazyLock,Mutex};
use mod_api::ClientHost;
const LIMIT:f64=30_000_000.;
const MAX_FACTS:usize=64;
#[derive(Clone,Copy,Debug,PartialEq)]
pub(crate) struct Scale{pub factor:f64,pub observed:bool}
fn valid_scale(n:f64)->bool{n.is_finite()&&(1e-5..=30_000_000.).contains(&n)}
#[derive(Default)]
struct Book{archive:String,scales:HashMap<String,f64>}
static BOOK:LazyLock<Mutex<Book>>=LazyLock::new(||Mutex::new(Book::default()));
fn lock()->std::sync::MutexGuard<'static,Book>{BOOK.lock().unwrap_or_else(|e|e.into_inner())}
pub(crate) fn clear(){*lock()=Book::default();}
/// One real dimension-type read, at most once per 40 ticks (or immediately
/// before entering the editor). Host returns only resident client levels.
pub(crate) fn observe(host:&dyn ClientHost,archive:&str){
 if archive.is_empty(){clear();return}
 let Some(level)=host.client_session().client_level()else{return};
 let Some(dim)=level.dimension().id(host)else{return};
 let Some(facts)=level.dimension_type(host)else{return};
 if !valid_scale(facts.coordinate_scale){return}
 let mut b=lock();if b.archive!=archive{*b=Book{archive:archive.to_owned(),..Default::default()};}
 if b.scales.len()<MAX_FACTS||b.scales.contains_key(&dim){b.scales.insert(dim,facts.coordinate_scale);}
}
pub(crate) fn lookup(archive:&str,dim:&str)->Option<Scale>{
 if dim.is_empty(){return None}
 let b=lock();
 if b.archive==archive{if let Some(f)=b.scales.get(dim){return Some(Scale{factor:*f,observed:true})}}
 // Default vanilla ratio is explicitly labelled as such. Never assume a
 // data pack/mod dimension is equivalent to an overworld even if its name is.
 let factor=match dim{"minecraft:overworld"|"minecraft:the_end"=>1.,"minecraft:the_nether"=>8.,_=>return None};
 Some(Scale{factor,observed:false})
}
pub(crate) fn parse_xz(raw:&str)->Option<f64>{
 raw.trim().parse::<f64>().ok().filter(|v|v.is_finite()&&v.abs()<=LIMIT)
}
pub(crate) fn parse_y(raw:&str)->Option<f64>{
 raw.trim().parse::<f64>().ok().filter(|v|v.is_finite()&&v.abs()<=100_000.)
}
pub(crate) fn format_coord(v:f64)->String{
 if v==0.{return "0".into()}
 let s=format!("{v:.6}");let trimmed=s.trim_end_matches('0').trim_end_matches('.');if trimmed=="-0"{"0".into()}else{trimmed.to_owned()}
}
#[derive(Clone,Debug)]
pub(crate) struct Anchor{pub dim:String,pub pos:[f64;2],pub rendered:[String;2]}
/// Use an unrounded anchor when the operator cycles between dimensions without
/// changing X/Z. A manually edited coordinate makes a new anchor.
pub(crate) fn anchor_for(previous:Option<&Anchor>,current:&str,raw:[String;2])->Option<Anchor>{
 let pos=[parse_xz(&raw[0])?,parse_xz(&raw[1])?];
 if let Some(a)=previous.filter(|a|a.rendered==raw){return Some(a.clone())}
 Some(Anchor{dim:current.to_owned(),pos,rendered:raw})
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(crate) enum ConvertError{Unknown,OutOfBounds}
pub(crate) fn convert(pos:[f64;2],from:Option<Scale>,to:Option<Scale>)->Result<([f64;2],bool),ConvertError>{
 let from=from.filter(|s|valid_scale(s.factor)).ok_or(ConvertError::Unknown)?;
 let to=to.filter(|s|valid_scale(s.factor)).ok_or(ConvertError::Unknown)?;
 let a=pos.map(|x|x*from.factor/to.factor);
 if !a.iter().all(|x|x.is_finite()&&x.abs()<=LIMIT){return Err(ConvertError::OutOfBounds)}
 Ok((a,from.observed&&to.observed))
}
/// Negative blocks need floor (e.g. -1 in overworld maps to -1, not 0).
pub(crate) fn portal_block(world:[i32;3],dim:&str,archive:&str)->Option<(i32,i32)>{
 let target=match dim{"minecraft:overworld"=>"minecraft:the_nether","minecraft:the_nether"=>"minecraft:overworld",_=>return None};
 // Map click denotes a block; use its integer location, not a lossy
 // truncating divide. For a real teleport command, centre that destination.
 let (p,_)=convert([world[0]as f64,world[2]as f64],lookup(archive,dim),lookup(archive,target)).ok()?;
 let (x,z)=(p[0].floor()as i32,p[1].floor()as i32);(valid_block(x)&&valid_block(z)).then_some((x,z))
}
pub(crate) fn valid_block(x:i32)->bool{(-30_000_000..30_000_000).contains(&x)}
pub(crate) fn block_center(x:i32)->String{format!("{:.1}",f64::from(x)+0.5)}
#[cfg(test)]mod tests{
 use super::*;
 #[test]fn correct_negative_portals_and_command_centers(){
  assert_eq!(portal_block([-1,64,-9],"minecraft:overworld",""),Some((-1,-2)));
  assert_eq!(portal_block([-1,64,-9],"minecraft:the_nether",""),Some((-8,-72)));
  assert_eq!(portal_block([30_000_000,64,30_000_000],"minecraft:the_nether",""),None);
  assert_eq!(portal_block([3_750_000,64,0],"minecraft:the_nether",""),None);assert!(valid_block(-30_000_000));assert!(!valid_block(30_000_000));assert_eq!(block_center(-1),"-0.5");assert_eq!(block_center(-9),"-8.5");assert_eq!(block_center(0),"0.5");
 }
 #[test]fn custom_scale_unknown_and_real_ratios(){
  assert!(lookup("","custom:unknown").is_none());
  let real=|factor|Some(Scale{factor,observed:true});
  assert_eq!(convert([-16.,12.],real(2.),real(8.)),Ok(([-4.,3.],true)));
  assert_eq!(convert([1.,2.],None,real(8.)),Err(ConvertError::Unknown));
  assert_eq!(convert([30_000_000.,2.],real(8.),real(1.)),Err(ConvertError::OutOfBounds));
  assert_eq!(convert([1.,2.],real(f64::NAN),real(1.)),Err(ConvertError::Unknown));
 }
 #[test]fn round_trip_keeps_anchor_and_manual_edit_replaces_it(){
  let raw=["-123.456789".into(),"0.123456".into()];
  let mut a=anchor_for(None,"minecraft:overworld",raw.clone()).unwrap();
  let (p,_)=convert(a.pos,lookup("",&a.dim),lookup("","minecraft:the_nether")).unwrap();
  a.rendered=p.map(format_coord);
  let next=anchor_for(Some(&a),"minecraft:the_nether",a.rendered.clone()).unwrap();
  assert_eq!(next.dim,"minecraft:overworld");
  assert_eq!(next.pos.map(format_coord),raw);
  let edited=["8".into(),a.rendered[1].clone()];let next=anchor_for(Some(&a),"minecraft:the_nether",edited).unwrap();
  assert_eq!(next.dim,"minecraft:the_nether");assert_eq!(next.pos[0],8.);
  assert!(parse_xz("NaN").is_none());assert!(parse_xz("30000001").is_none());assert!(parse_y("inf").is_none());
 }
}
