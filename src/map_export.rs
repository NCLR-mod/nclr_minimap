//! Read-only, bounded PNG export of the current explored archive/layer.
//! Uses the same saved tile format, plus the exact pending observations at
//! the instant of the user's click. No chunk generation or external sharing.
use super::*;
use mod_api::ConfigEntryKind;
use std::collections::BTreeMap;

const MAX_REGIONS:usize=4096; // SDK mod bulk root entry quota
const MAX_LISTED:usize=8192; // tolerate legacy roots, never walk indefinitely
const PAGE:u32=256;
const MAX_EDGE:u32=1024;
const MAX_Q:i32=1280; // MAX_SCALE*largest GUI cell (64*20)
const WORLD_LIMIT:i64=30_000_000;
const PAINT_PIXEL_BUDGET:usize=32_768;
const ENCODE_ROWS:u32=8;
type ExportResult<T>=Result<T,String>;

#[derive(Clone,Copy,Debug,Eq,PartialEq,Ord,PartialOrd,Hash)]
struct RegionId { q:i32, x:i32, z:i32 }
impl RegionId {
    fn tile(self)->(i32,i32){(self.x,self.z)}
    fn key(self,mode:u8,y:i32)->LevelKey{layer_key(self.q,mode,y)}
}
#[derive(Clone,Copy)]
struct Pending { at:(i32,i32), cell:Cell, legacy:bool }
#[derive(Default)]
struct Region {
    disk_len:Option<u64>,
    fingerprint:Option<u64>,
    pending:Vec<Pending>,
}
#[derive(Clone,Copy,Debug,Eq,PartialEq)]
struct Bounds { min:[i64;2], max:[i64;2] }
impl Bounds {
    fn include(&mut self,b:Self){for i in 0..2{self.min[i]=self.min[i].min(b.min[i]);self.max[i]=self.max[i].max(b.max[i]);}}
    fn spans(self)->[i64;2]{std::array::from_fn(|i|self.max[i]-self.min[i]+1)}
}
fn footprint(at:(i32,i32),q:i32)->Option<Bounds>{
    if !(1..=MAX_Q).contains(&q){return None}
    let q=i64::from(q);let center=[i64::from(at.0)*q,i64::from(at.1)*q];
    if center.iter().any(|v|v.abs()>WORLD_LIMIT+q/2){return None}
    let min=center.map(|v|(v-q/2).max(-WORLD_LIMIT));
    let max=center.map(|v|(v+(q-1)/2).min(WORLD_LIMIT));
    if (0..2).any(|i|min[i]>max[i]){return None}
    Some(Bounds{min,max})
}
fn parse_region(prefix:&str,name:&str,mode:u8,y:i32)->ExportResult<Option<RegionId>>{
    let Some(tail)=name.strip_prefix(prefix)else{return Ok(None)};
    let Some(tail)=tail.strip_suffix(".bin")else{return Err("地图分区文件名无效".into())};
    let pieces:Vec<_>=tail.split('_').collect();
    if pieces.len()!=5{return Err("地图分区文件名无效".into())}
    let n:Vec<i32>=pieces.iter().map(|s|s.parse::<i32>()).collect::<Result<_,_>>().map_err(|_|"地图分区文件名无效")?;
    if n[1]!=i32::from(mode)||n[2]!=y{return Ok(None)}
    if !(1..=MAX_Q).contains(&n[0]){return Err("地图分区采样间距超出支持范围".into())}
    let id=RegionId{q:n[0],x:n[3],z:n[4]};
    // Reject leading zeros, aliases, and arithmetic-overflowing region ids.
    if format!("{prefix}{}_{}_{}_{}_{}.bin",id.q,mode,y,id.x,id.z)!=name||
        id.x.checked_mul(TILE_EDGE).is_none()||id.z.checked_mul(TILE_EDGE).is_none(){
        return Err("地图分区文件名无效".into())
    }
    Ok(Some(id))
}
#[derive(Clone,Copy,Debug,Eq,PartialEq)]
struct Grid { bounds:Bounds, scale:i64, width:u32, height:u32 }
impl Grid{
    fn new(bounds:Bounds,max_q:i32)->Option<Self>{
        let [w,h]=bounds.spans();if w<=0||h<=0{return None}
        let ceil=|n:i64,d:i64|n.checked_add(d-1).map(|n|n/d);
        // Bound output size and per-sample painting work even for far-away
        // coarse samples. Never crop any recorded region to meet the limit.
        let scale=ceil(w.max(h),i64::from(MAX_EDGE))?.max(ceil(i64::from(max_q),16)?).max(1);
        let width=u32::try_from(ceil(w,scale)?).ok()?;let height=u32::try_from(ceil(h,scale)?).ok()?;
        if width==0||height==0||width>MAX_EDGE||height>MAX_EDGE{return None}
        Some(Self{bounds,scale,width,height})
    }
}
#[derive(Clone,Copy)]
struct Pixel { q:u16, color:u32, dist:u64 }
const EMPTY:Pixel=Pixel{q:u16::MAX,color:0,dist:u64::MAX};
struct Raster { grid:Grid, pixels:Vec<Pixel> }
impl Raster{
    fn new(grid:Grid)->Self {Self{grid,pixels:vec![EMPTY;(grid.width*grid.height)as usize]}}
    fn paint(&mut self,s:Sample)->ExportResult<()>{
        let b=footprint(s.at,s.q).ok_or("地图像素超出世界范围")?;
        let g=self.grid;let to=|v:i64,i:usize|(v-g.bounds.min[i]).div_euclid(g.scale);
        let x0=to(b.min[0],0).max(0);let z0=to(b.min[1],1).max(0);
        let x1=to(b.max[0],0).min(i64::from(g.width)-1);let z1=to(b.max[1],1).min(i64::from(g.height)-1);
        let center=[i64::from(s.at.0)*i64::from(s.q)*2,i64::from(s.at.1)*i64::from(s.q)*2];
        for z in z0..=z1{for x in x0..=x1{
            let i=z as usize*g.width as usize+x as usize;
            let dx=center[0]-(g.bounds.min[0]*2+2*x*g.scale+g.scale-1);
            let dz=center[1]-(g.bounds.min[1]*2+2*z*g.scale+g.scale-1);
            let distance=(dx*dx+dz*dz)as u64;let q=s.q as u16;let color=if s.color==0{0}else{s.color|0xFF00_0000};
            let p=&mut self.pixels[i];
            // Actual finer samples always win; ties are stable and choose the
            // nearest observed point, never invent terrain by interpolation.
            if (q,distance,color)<(p.q,p.dist,p.color){*p=Pixel{q,color,dist:distance};}
        }}
        Ok(())
    }
}
#[derive(Clone,Copy)]
struct Sample { at:(i32,i32), q:i32, color:u32 }
struct Edges{east:[i32;64],south:[i32;64]}
impl Edges{
    fn read(c:&HashMap<(i32,i32),Cell>,id:RegionId)->Self{
        let base=[id.x*TILE_EDGE,id.z*TILE_EDGE];
        Self{east:std::array::from_fn(|i|c.get(&(base[0]+63,base[1]+i as i32)).filter(|v|v.color!=0).map_or(i32::MIN,|v|v.top)),
             south:std::array::from_fn(|i|c.get(&(base[0]+i as i32,base[1]+63)).filter(|v|v.color!=0).map_or(i32::MIN,|v|v.top))}
    }
}

// Dependency-free, standards-compliant PNG: RGBA8, one zlib stream of stored
// DEFLATE blocks split across IDAT chunks, incremental Adler32 and chunk CRC.
fn crc_table()->[u32;256]{std::array::from_fn(|i|{let mut v=i as u32;for _ in 0..8{v=if v&1==1{0xedb88320^(v>>1)}else{v>>1};}v})}
fn chunk(out:&mut Vec<u8>,kind:&[u8;4],data:&[u8],crc:&[u32;256]){
    out.extend_from_slice(&(data.len()as u32).to_be_bytes());out.extend_from_slice(kind);out.extend_from_slice(data);
    let mut c=0xffffffffu32;for &b in kind.iter().chain(data){c=crc[((c^u32::from(b))&255)as usize]^(c>>8);}
    out.extend_from_slice(&(!c).to_be_bytes());
}
struct Png { out:Vec<u8>, crc:[u32;256], row:u32, a:u32, b:u32 }
impl Png {
    fn new(g:Grid,dim:&str,mode:u8,y:i32,color:u8)->Self{
        let crc=crc_table();let mut out=Vec::with_capacity(((g.width*4+1)*g.height)as usize+4096);out.extend_from_slice(b"\x89PNG\r\n\x1a\n");let mut header=Vec::with_capacity(13);
        header.extend_from_slice(&g.width.to_be_bytes());header.extend_from_slice(&g.height.to_be_bytes());header.extend_from_slice(&[8,6,0,0,0]);
        chunk(&mut out,b"IHDR",&header,&crc);
        // Standard PNG tEXt metadata so the exported terrain can be located in
        // the world. The archive key/server address and waypoints are omitted.
        let info=format!("NCLR map\0dimension={};layer={mode};y={y};color={color};x_min={};z_min={};blocks_per_pixel={};x_max={};z_max={}",
            dim,g.bounds.min[0],g.bounds.min[1],g.scale,g.bounds.max[0],g.bounds.max[1]);
        chunk(&mut out,b"tEXt",info.as_bytes(),&crc);
        Self{out,crc,row:0,a:1,b:0}
    }
    fn step(&mut self,r:&Raster)->bool{
        let g=r.grid;let last=(self.row+ENCODE_ROWS).min(g.height);let n=((last-self.row)*(g.width*4+1))as usize;
        // 8*4097 is safely below the 65535-byte stored-block limit.
        let mut block=Vec::with_capacity(n+11);
        if self.row==0{block.extend_from_slice(&[0x78,0x01]);}
        let final_block=last==g.height;let len=n as u16;
        block.push(u8::from(final_block));block.extend_from_slice(&len.to_le_bytes());block.extend_from_slice(&(!len).to_le_bytes());
        let start=block.len();
        for z in self.row..last{
            block.push(0); // PNG filter None
            for x in 0..g.width{
                let c=r.pixels[(z*g.width+x)as usize].color;
                block.extend_from_slice(&[(c>>16)as u8,(c>>8)as u8,c as u8,(c>>24)as u8]);
            }
        }
        for &byte in &block[start..]{self.a=(self.a+u32::from(byte))%65521;self.b=(self.b+self.a)%65521;}
        if final_block{block.extend_from_slice(&((self.b<<16)|self.a).to_be_bytes());}
        chunk(&mut self.out,b"IDAT",&block,&self.crc);self.row=last;
        if final_block{chunk(&mut self.out,b"IEND",&[],&self.crc);}
        final_block
    }
}

#[derive(Clone,Copy,PartialEq,Eq)]
enum Stage { Prepare, List, Bounds, Paint, Png, Save }
struct Job{
    archive:String,dim:String,mode:u8,y:i32,color:u8,prefix:String,cursor:String,
    stage:Stage,regions:BTreeMap<RegionId,Region>,order:Vec<RegionId>,index:usize,listed:usize,prep_ticks:u16,
    bounds:Option<Bounds>,max_q:i32,edges:HashMap<RegionId,Edges>,
    work:Vec<Sample>,work_index:usize,raster:Option<Raster>,png:Option<Png>,
}
impl Job{
    fn new(archive:String,dim:String,mode:u8,y:i32,color:u8)->Self{
        let y=if mode==0{0}else{y};let prefix=format!("maptile_{:016x}_{:016x}_",fnv1a(archive.as_bytes()),fnv1a(dim.as_bytes()));
        Self{archive,dim,mode,y,color,cursor:prefix.clone(),prefix,stage:Stage::List,
            regions:BTreeMap::new(),order:vec![],index:0,listed:0,prep_ticks:0,bounds:None,max_q:1,edges:HashMap::new(),work:vec![],work_index:0,raster:None,png:None}
    }
    fn name(&self,id:RegionId)->String{tile_name(&self.archive,&self.dim,id.key(self.mode,self.y),id.tile())}
    fn add_pending(&mut self,q:i32,p:Pending)->ExportResult<()>{
        footprint(p.at,q).ok_or("待保存的地图像素超出世界范围")?;
        let (x,z)=tile_of(p.at);let id=RegionId{q,x,z};
        self.regions.entry(id).or_default().pending.push(p);self.limit()
    }
    fn limit(&self)->ExportResult<()>{
        if self.regions.len()>MAX_REGIONS{Err("地图分区超过 4096 个，未导出不完整的图片".into())}else{Ok(())}
    }
    fn add_listed(&mut self,name:&str,kind:ConfigEntryKind,len:u64)->ExportResult<()>{
        let Some(id)=parse_region(&self.prefix,name,self.mode,self.y)?else{return Ok(())};
        if kind!=ConfigEntryKind::File||len<12||len>12+TILE_CELLS as u64*20{return Err("地图分区损坏，导出取消".into())}
        let r=self.regions.entry(id).or_default();
        if r.disk_len.replace(len).is_some(){return Err("地图分区重复，导出取消".into())}
        self.limit()
    }
    fn finish_list(&mut self)->ExportResult<()>{
        if self.regions.is_empty(){return Err("当前地图层尚未记录地形".into())}
        self.order=self.regions.keys().copied().collect();self.stage=Stage::Bounds;self.index=0;Ok(())
    }
    fn list_step(&mut self,files:&dyn ConfigFiles)->ExportResult<()>{
        // Exact prefix is a valid lexical cursor even if no such file exists.
        // The SDK page is sorted: all matching names are contiguous; never
        // open files belonging to other archives or dimensions.
        let page=match files.list(&ConfigPath::root(),Some(&self.cursor),PAGE){
            Ok(page)=>page,
            Err(ConfigFileError::NotFound) if self.cursor==self.prefix=>vec![],
            Err(e)=>return Err(format!("读取地图目录失败：{e}")),
        };
        if page.is_empty(){return self.finish_list()}
        for e in page{
            if e.name<=self.cursor{return Err("地图目录分页失效，导出取消".into())}
            if !e.name.starts_with(&self.prefix){return self.finish_list()}
            self.listed+=1;if self.listed>MAX_LISTED{return Err("地图目录过大，导出已取消".into())}
            self.add_listed(&e.name,e.stat.kind,e.stat.len)?;
            self.cursor=e.name;
        }
        Ok(())
    }
    fn read_region(&mut self,files:&dyn ConfigFiles,id:RegionId,verify:bool)->ExportResult<HashMap<(i32,i32),Cell>>{
        let name=self.name(id);let path=ConfigPath::new(&name).map_err(|e|e.to_string())?;
        let region=self.regions.get_mut(&id).ok_or("地图分区索引失效")?;
        let (mut cells,hash)=if let Some(len)=region.disk_len{
            let bytes=files.read(&path).map_err(|e|format!("地图分区读取失败：{e}"))?;
            if bytes.len()as u64!=len{return Err("地图分区在导出时被修改，已取消".into())}
            let hash=fnv1a(&bytes);
            let cells=tile_decode(&bytes,id.tile()).ok_or("地图分区损坏，导出取消")?;
            (cells,hash)
        }else{
            if files.stat(&path).map_err(|e|e.to_string())?.is_some(){return Err("地图分区在导出时被修改，已取消".into())}
            (HashMap::new(),0)
        };
        if verify&&region.fingerprint!=Some(hash){return Err("地图分区在导出时被修改，已取消".into())}
        region.fingerprint=Some(hash);
        for p in &region.pending{merge_tile_cell(&mut cells,p.at,p.cell,p.legacy);}
        Ok(cells)
    }
    fn bounds_step(&mut self,files:&dyn ConfigFiles)->ExportResult<()>{
        if self.index==self.order.len(){
            let b=self.bounds.ok_or("当前地图层尚未记录地形")?;
            let g=Grid::new(b,self.max_q).ok_or("地图导出范围无效")?;
            self.raster=Some(Raster::new(g));self.index=0;self.stage=Stage::Paint;
            return Ok(())
        }
        let id=self.order[self.index];let cells=self.read_region(files,id,false)?;
        if self.color==0&&self.mode!=1{self.edges.insert(id,Edges::read(&cells,id));}
        for &p in cells.keys(){
            let b=footprint(p,id.q).ok_or("地图像素超出世界范围")?;
            if let Some(bounds)=self.bounds.as_mut(){bounds.include(b)}else{self.bounds=Some(b)}
            self.max_q=self.max_q.max(id.q);
        }
        self.index+=1;Ok(())
    }
    fn samples(&self,id:RegionId,c:&HashMap<(i32,i32),Cell>)->Vec<Sample>{
        c.iter().filter(|(_,v)|v.recorded()).map(|(&at,v)|{
            let mut cell=*v;
            if self.color==0&&v.color!=0{
                let north=c.get(&(at.0,at.1-1)).filter(|v|v.color!=0).map(|v|v.top).or_else(||{
                    if at.1.rem_euclid(64)!=0{return None}
                    self.edges.get(&RegionId{z:id.z-1,..id}).map(|e|e.south[at.0.rem_euclid(64)as usize]).filter(|&x|x!=i32::MIN)
                }).unwrap_or(v.top);
                let west=c.get(&(at.0-1,at.1)).filter(|v|v.color!=0).map(|v|v.top).or_else(||{
                    if at.0.rem_euclid(64)!=0{return None}
                    self.edges.get(&RegionId{x:id.x-1,..id}).map(|e|e.east[at.1.rem_euclid(64)as usize]).filter(|&x|x!=i32::MIN)
                }).unwrap_or(v.top);
                cell.shaded=shade_color(v.color,shade_heights(self.mode,v.y,v.top,north,west));
            }
            Sample{at,q:id.q,color:mode_cell_color(&cell,self.color)}
        }).collect()
    }
    fn paint_step(&mut self,files:&dyn ConfigFiles)->ExportResult<()>{
        if self.work_index==self.work.len(){
            if self.index==self.order.len(){
                let r=self.raster.as_ref().ok_or("地图导出状态无效")?;
                self.png=Some(Png::new(r.grid,&self.dim,self.mode,self.y,self.color));
                self.edges.clear();self.regions.clear();self.stage=Stage::Png;return Ok(())
            }
            let id=self.order[self.index];let cells=self.read_region(files,id,true)?;
            self.work=self.samples(id,&cells);self.work_index=0;self.index+=1;
        }
        let raster=self.raster.as_mut().ok_or("地图导出状态无效")?;
        // A fine sample paints one or a few pixels; large q cells can paint
        // a rectangle. Bound work by worst-case pixel coverage instead of
        // throttling all dense regions to the coarse-sample batch size.
        let q=self.work.get(self.work_index).map_or(1,|s|i64::from(s.q));
        let side=(q/raster.grid.scale+2)as usize;
        let batch=(PAINT_PIXEL_BUDGET/(side*side)).clamp(1,TILE_CELLS);
        let stop=(self.work_index+batch).min(self.work.len());
        for sample in &self.work[self.work_index..stop]{raster.paint(*sample)?;}
        self.work_index=stop;Ok(())
    }
    fn encode_step(&mut self)->ExportResult<()>{
        let r=self.raster.as_ref().ok_or("地图导出状态无效")?;
        let p=self.png.as_mut().ok_or("地图导出状态无效")?;
        if p.step(r){self.stage=Stage::Save;}
        Ok(())
    }
    fn save(&self,files:&dyn ConfigFiles,now:u64)->ExportResult<(String,Grid)>{
        let r=self.raster.as_ref().ok_or("地图导出状态无效")?;
        let png=self.png.as_ref().ok_or("地图导出状态无效")?;
        if png.row!=r.grid.height||png.out.len()>5*1024*1024{return Err("地图图片未完成或超出大小预算".into())}
        let key=fnv1a(format!("{}|{}|{}|{}",self.archive,self.dim,self.mode,self.y).as_bytes())as u32;
        // Write the completed PNG in one atomic bulk-data operation. A new
        // name per export; no deleting or overwriting any existing map files.
        for i in 0..100u32{
            let name=format!("map_{key:08x}_{now:x}_{i}.png");
            let path=ConfigPath::new(&format!("exports/{name}")).map_err(|e|e.to_string())?;
            if files.stat(&path).map_err(|e|e.to_string())?.is_some(){continue}
            files.write(&path,&png.out).map_err(|e|format!("保存 PNG 失败：{e}"))?;
            if !files.stat(&path).map_err(|e|format!("PNG 写入结果无法确认：{e}"))?.is_some_and(|s|s.kind==ConfigEntryKind::File&&s.len==png.out.len()as u64){return Err("PNG 写入结果无法确认".into())}
            return Ok((name,r.grid))
        }
        Err("无法创建新的 PNG 文件名".into())
    }
    fn progress(&self)->String{
        match self.stage{
            Stage::Prepare=>"正在保存已有地图 · 再点取消".into(),
            Stage::List=>format!("正在查找地图分区 {} · 再点取消",self.regions.len()),
            Stage::Bounds=>format!("正在检查地图 {}/{} · 再点取消",self.index,self.order.len()),
            Stage::Paint=>format!("正在绘制 PNG {}/{} · 再点取消",self.index,self.order.len()),
            Stage::Png=>format!("正在编码 PNG {}% · 再点取消",self.png.as_ref().zip(self.raster.as_ref()).map_or(0,|(p,r)|p.row*100/r.grid.height.max(1))),
            Stage::Save=>"正在保存 PNG…".into(),
        }
    }
}

static EXPORT:Mutex<Option<Job>>=Mutex::new(None);
pub(super) fn active()->bool {lock(&EXPORT).is_some()}
pub(super) fn preparing()->bool{lock(&EXPORT).as_ref().is_some_and(|j|j.stage==Stage::Prepare)}
/// Let the ordinary archive writer drain pending observations before freezing
/// region writes for export. Do not extend the crash-loss window by pausing
/// unsaved map data for the duration of a large image export.
pub(super) fn prepare_tick(host:&mut dyn ClientHost){
    let (archive,blocked,failed,recovering,pending)={let st=lock(&STATE);
        (st.world_key.clone(),st.storage_blocked,st.save_error,st.recovering,dirty_pixels(&st.caches))};
    let open=is_open(host);
    let mut guard=lock(&EXPORT);let Some(job)=guard.as_mut().filter(|j|j.stage==Stage::Prepare)else{return};
    job.prep_ticks=job.prep_ticks.saturating_add(1);
    let problem=if !open||job.archive!=archive{Some("地图已切换，已取消导出")}
        else if blocked||failed{Some("地图存档保存失败，已取消导出")}
        else if job.prep_ticks>=1200{Some("地图保存尚未完成，稍后可重新导出")}
        else{None};
    if let Some(reason)=problem{*guard=None;drop(guard);say(reason);let _=host.chat_line(Text::literal(reason));return}
    if !recovering&&pending==0{
        job.stage=Stage::List;
        drop(guard);say("地图已保存，开始导出 PNG");
    }
}
pub(super) fn cancel(){*lock(&EXPORT)=None;}
pub(super) fn toggle(host:&dyn ClientHost){
    if active(){cancel();say("已取消地图导出");return}
    let Some(archive)=confirmed_archive(host)else{say("请先确认地图档案");return};
    let result=(||->ExportResult<Job>{
        let st=lock(&STATE);if st.world_key!=archive{return Err("地图档案已切换".into())}
        let dim=view_dim_of(&st);if dim.is_empty(){return Err("当前地图维度未知".into())}
        let cave=view_cave(&st);let mut job=Job::new(archive,dim.clone(),cave.mode,cave.y,st.color_mode);
        // Snapshot all unsaved recorded cells from this exact layer. Clean
        // resident cells already exist in region files; never export unrelated
        // archives, dimensions, layer heights, waypoints or live entities.
        if let Some(cache)=st.caches.get(&dim){
            let mut count=0;
            for (&key,l) in &cache.levels{
                if key.1!=job.mode||key.2!=job.y{continue}
                for &at in &l.dirty_cells{
                    let cell=*l.cells.get(&at).filter(|c|c.recorded()).ok_or("地图待保存像素无效")?;
                    count+=1;if count>BACKPRESSURE_CELLS{return Err("待保存地图太多，请稍后重试".into())}
                    job.add_pending(key.0,Pending{at,cell,legacy:l.legacy_cells.contains(&at)})?;
                }
            }
        }
        Ok(job)
    })();
    match result{Ok(mut job)=>{job.stage=Stage::Prepare;*lock(&EXPORT)=Some(job);say("开始导出当前地图层 · 再点取消");},Err(e)=>say(&e)}
}
pub(super) fn tick(host:&mut dyn ClientHost){
    let Some(mut job)=lock(&EXPORT).take()else{return};
    if !is_open(host)||confirmed_archive(host).as_deref()!=Some(job.archive.as_str()){say("地图已切换，已取消导出");return}
    // Never do directory scans, many reads or PNG encoding in a render/input
    // callback. Small actual-tick slices, checked against the host clock.
    let start=host.millis();let files=host.data_files();let mut result=Ok(());
    for _ in 0..4{
        let stage=job.stage;
        result=match stage{
            Stage::Prepare=>Err("地图导出准备状态无效".into()),
            Stage::List=>job.list_step(files),
            Stage::Bounds=>job.bounds_step(files),
            Stage::Paint=>job.paint_step(files),
            Stage::Png=>job.encode_step(),
            Stage::Save=>{
                match job.save(files,start){
                    Ok((name,g))=>{
                        say(&format!("PNG 已保存：{}×{}",g.width,g.height));
                        let _=host.chat_line(Text::literal(format!("地图已导出到 horizon-mod-data/nclr_minimap/exports/{name}（{}×{}，每像素 {} 格）",g.width,g.height,g.scale)));
                    }
                    Err(e)=>{say(&e);let _=host.chat_line(Text::literal(e));}
                }
                return
            }
        };
        if result.is_err()||stage==Stage::List||host.millis().saturating_sub(start)>=5{break}
    }
    match result{
        Ok(())=>{if cfg::ticks()%10==0{say(&job.progress());}*lock(&EXPORT)=Some(job);}
        Err(e)=>{say(&e);let _=host.chat_line(Text::literal(e));}
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use std::cell::{Cell as Flag,RefCell};
    use mod_api::{ConfigEntry,ConfigStat};
    #[derive(Default)]
    struct Files { data:RefCell<BTreeMap<String,Vec<u8>>>,fail_write:Flag<bool>,fail_read:Flag<bool> }
    fn stat(n:u64)->ConfigStat{ConfigStat::from(mod_api::__private::built::ConfigStat{kind:ConfigEntryKind::File,len:n,modified_millis:1})}
    impl ConfigFiles for Files{
        fn read(&self,p:&ConfigPath)->Result<Vec<u8>,ConfigFileError>{if self.fail_read.get(){return Err(ConfigFileError::Io("read failure".into()))}self.data.borrow().get(p.as_str()).cloned().ok_or(ConfigFileError::NotFound)}
        fn write(&self,p:&ConfigPath,b:&[u8])->Result<(),ConfigFileError>{if self.fail_write.get(){return Err(ConfigFileError::Io("write failure".into()))}self.data.borrow_mut().insert(p.as_str().to_owned(),b.to_vec());Ok(())}
        fn list(&self,_:&ConfigPath,after:Option<&str>,limit:u32)->Result<Vec<ConfigEntry>,ConfigFileError>{
            Ok(self.data.borrow().iter().filter(|(n,_)|!n.contains('/')&&after.is_none_or(|a|n.as_str()>a)).take(limit as usize).map(|(name,v)|ConfigEntry::from(mod_api::__private::built::ConfigEntry{name:name.clone(),stat:stat(v.len()as u64)})).collect())
        }
        fn stat(&self,p:&ConfigPath)->Result<Option<ConfigStat>,ConfigFileError>{Ok(self.data.borrow().get(p.as_str()).map(|v|stat(v.len()as u64)))}
        fn delete(&self,_:&ConfigPath)->Result<(),ConfigFileError>{panic!("export must not delete files")}
    }
    fn cell(color:u32)->Cell{Cell{color,y:65,top:67,sky_light:15,..Default::default()}}
    fn insert(files:&Files,j:&Job,id:RegionId,p:(i32,i32),color:u32){
        let cells=[(p,cell(color))].into_iter().collect();files.data.borrow_mut().insert(j.name(id),tile_encode(&cells,id.tile()));
    }
    fn finish(j:&mut Job,f:&Files)->ExportResult<()>{
        for _ in 0..20_000{
            match j.stage{
                Stage::Prepare=>return Err("test job should start at listing".into()),
                Stage::List=>j.list_step(f)?,
                Stage::Bounds=>j.bounds_step(f)?,
                Stage::Paint=>j.paint_step(f)?,
                Stage::Png=>j.encode_step()?,
                Stage::Save=>return Ok(()),
            }
        }
        Err("job stuck".into())
    }
    // Independently parse PNG chunks, check CRCs/Adler, decode stored blocks.
    fn raw_png(png:&[u8])->(u32,u32,Vec<u8>){
        assert_eq!(&png[..8],b"\x89PNG\r\n\x1a\n");let mut i=8;let mut z=vec![];let mut size=(0,0);let mut ended=false;
        let be=|b:&[u8]|u32::from_be_bytes(b.try_into().unwrap());
        while i<png.len(){
            let n=be(&png[i..i+4])as usize;let kind=&png[i+4..i+8];let data=&png[i+8..i+8+n];
            // Independent CRC bit-by-bit, not the encoder's table.
            let mut crc=0xffffffffu32;for &b in kind.iter().chain(data){crc^=u32::from(b);for _ in 0..8{crc=if crc&1==1{0xedb88320^(crc>>1)}else{crc>>1};}}
            assert_eq!(!crc,be(&png[i+8+n..i+12+n]));
            if kind==b"IHDR"{size=(be(&data[..4]),be(&data[4..8]));assert_eq!(&data[8..],&[8,6,0,0,0]);}
            if kind==b"IDAT"{z.extend_from_slice(data);}
            if kind==b"IEND"{ended=true;assert_eq!(n,0);}
            i+=n+12;
        }
        assert!(ended);assert_eq!(&z[..2],&[0x78,1]);let mut i=2;let mut raw=vec![];
        loop{
            let last=z[i];assert!(last==0||last==1);let len=u16::from_le_bytes([z[i+1],z[i+2]]);
            assert_eq!(!len,u16::from_le_bytes([z[i+3],z[i+4]]));i+=5;
            raw.extend_from_slice(&z[i..i+len as usize]);i+=len as usize;if last==1{break}
        }
        let(mut a,mut b)=(1u32,0u32);for &v in &raw{a=(a+u32::from(v))%65521;b=(a+b)%65521;}
        assert_eq!((b<<16)|a,be(&z[i..]));assert_eq!(raw.len(),(size.0*4+1)as usize*size.1 as usize);
        (size.0,size.1,raw)
    }
    #[test]fn complete_png_reads_disk_and_pending_without_crossing_archive_or_layer(){
        let f=Files::default();let mut j=Job::new("world_a".into(),"minecraft:overworld".into(),0,64,1);
        let a=RegionId{q:1,x:-1,z:0};let b=RegionId{q:1,x:1,z:0};
        insert(&f,&j,a,(-1,0),0xff112233);insert(&f,&j,b,(64,0),0xff445566);
        // Different archive and same dimension, same coordinates must not be read.
        let other=Job::new("world_b".into(),j.dim.clone(),0,0,1);insert(&f,&other,b,(110,0),0xffabcdef);
        let cave=Job::new(j.archive.clone(),j.dim.clone(),2,64,1);insert(&f,&cave,b,(111,0),0xffabcdef);
        let nether=Job::new(j.archive.clone(),"minecraft:the_nether".into(),0,0,1);insert(&f,&nether,b,(112,0),0xffabcdef);
        j.add_pending(1,Pending{at:(64,0),cell:Cell{y:99,top:99,..cell(0xff0a0b0c)},legacy:false}).unwrap();
        j.add_pending(1,Pending{at:(65,0),cell:cell(0xff101010),legacy:false}).unwrap();
        j.add_pending(1,Pending{at:(130,1),cell:cell(0xff998877),legacy:false}).unwrap(); // not yet on disk
        let before=f.data.borrow().clone();
        finish(&mut j,&f).unwrap();let (w,h,raw)=raw_png(&j.png.as_ref().unwrap().out);
        assert_eq!((w,h),(132,2));assert_eq!(j.raster.as_ref().unwrap().grid.bounds.min,[-1,0]);
        let get=|x:usize,z:usize|{let i=z*(w as usize*4+1)+1+4*x;&raw[i..i+4]};
        assert_eq!(get(0,0)[3],255);assert_eq!(get(1,0),&[0,0,0,0]);assert_eq!(get(65,0)[3],255);
        assert_eq!(get(65,0),&[(height_color(99)>>16)as u8,(height_color(99)>>8)as u8,height_color(99)as u8,255]);
        assert_eq!(get(131,1)[3],255);
        assert_eq!(before,*f.data.borrow());let (one,_)=j.save(&f,123).unwrap();let (two,_)=j.save(&f,123).unwrap();assert_ne!(one,two);
        assert_eq!(f.data.borrow().len(),before.len()+2);
        f.fail_write.set(true);assert!(j.save(&f,124).is_err());assert_eq!(f.data.borrow().len(),before.len()+2);
        // Supply a test PNG to an independent external decoder when requested.
        if let Ok(path)=std::env::var("NCLR_MAP_PNG_TEST"){std::fs::write(path,&j.png.as_ref().unwrap().out).unwrap();}
    }
    #[test]fn signed_bounds_coarse_coverage_and_fine_priority(){
        let g=Grid::new(Bounds{min:[-2,-2],max:[2,2]},4).unwrap();let mut r=Raster::new(g);
        r.paint(Sample{at:(0,0),q:1,color:0xff102030}).unwrap();
        r.paint(Sample{at:(0,0),q:4,color:0xffaabbcc}).unwrap();
        assert_eq!(r.pixels[12].color,0xff102030);assert_eq!(r.pixels[0].color,0xffaabbcc);
        assert_eq!(r.pixels[24].color,0); // outside the coarse cell
        // A real finer empty sample must punch a transparent pixel through
        // a coarser stale colour in either painting order.
        let mut r=Raster::new(g);
        r.paint(Sample{at:(0,0),q:1,color:0}).unwrap();
        r.paint(Sample{at:(0,0),q:4,color:0xffaabbcc}).unwrap();
        assert_eq!(r.pixels[12].color,0);assert_eq!(r.pixels[12].q,1);
        let mut r=Raster::new(g);
        r.paint(Sample{at:(0,0),q:4,color:0xffaabbcc}).unwrap();
        r.paint(Sample{at:(0,0),q:1,color:0}).unwrap();
        assert_eq!(r.pixels[12].color,0);assert_eq!(r.pixels[0].color,0xffaabbcc);
        let far=Grid::new(Bounds{min:[-30_000_000,-2],max:[30_000_000,2]},1).unwrap();
        assert!(far.width<=1024&&far.scale>1);assert!(footprint((i32::MAX,0),1280).is_none());
    }
    #[test]fn invalid_or_changed_archive_never_yields_output(){
        let f=Files::default();let mut j=Job::new("world".into(),"dim".into(),0,0,0);
        let id=RegionId{q:1,x:0,z:0};insert(&f,&j,id,(0,0),0xff112233);
        while j.stage==Stage::List{j.list_step(&f).unwrap()}
        while j.stage==Stage::Bounds{j.bounds_step(&f).unwrap()}
        insert(&f,&j,id,(0,0),0xff445566);
        assert!(j.paint_step(&f).is_err());assert!(!f.data.borrow().keys().any(|n|n.ends_with(".png")));
        let mut bad=Job::new("world".into(),"dim".into(),0,0,0);
        let mut bytes=vec![0;32];bytes[..8].copy_from_slice(TILE_MAGIC);
        f.data.borrow_mut().insert(bad.name(id),bytes);
        assert!(finish(&mut bad,&f).is_err());
        assert!(parse_region(&bad.prefix,&format!("{}1_0_0_00_0.bin",bad.prefix),0,0).is_err());
    }
    #[test]fn true_paged_listing_past_first_page(){
        let f=Files::default();let mut j=Job::new("world".into(),"dim".into(),2,32,0);
        for x in 0..(PAGE as i32+3){let id=RegionId{q:1,x,z:0};insert(&f,&j,id,(x*64,0),0xff112233);}
        j.list_step(&f).unwrap();assert_eq!(j.regions.len(),PAGE as usize);assert!(j.stage==Stage::List);
        j.list_step(&f).unwrap();j.list_step(&f).unwrap();assert_eq!(j.order.len(),PAGE as usize+3);
        assert!(j.stage==Stage::Bounds);
    }
    #[test]fn standard_export_preserves_cross_region_height_shading(){
        let f=Files::default();let mut j=Job::new("world".into(),"minecraft:overworld".into(),0,0,0);
        let ids=[RegionId{q:1,x:1,z:1},RegionId{q:1,x:0,z:1},RegionId{q:1,x:1,z:0}];
        let vals=[((64,64),65),((63,64),64),((64,63),63)];
        for (id,(p,top)) in ids.into_iter().zip(vals){
            let cells=[(p,Cell{top,y:top,..cell(0xff627b42)})].into_iter().collect();
            f.data.borrow_mut().insert(j.name(id),tile_encode(&cells,id.tile()));
        }
        finish(&mut j,&f).unwrap();let r=j.raster.as_ref().unwrap();
        let i=((64-r.grid.bounds.min[1])*i64::from(r.grid.width)+64-r.grid.bounds.min[0])as usize;
        let expected=shade_color(0xff627b42,shade_heights(0,65,65,63,64));
        assert_eq!(r.pixels[i].color,expected);
    }
    #[test]fn multiblock_png_roundtrip(){
        let g=Grid::new(Bounds{min:[0,0],max:[1023,18]},1).unwrap();let mut r=Raster::new(g);r.pixels.fill(Pixel{q:1,color:0xffabcdef,dist:0});
        let mut p=Png::new(g,"minecraft:overworld",0,0,0);while !p.step(&r){}
        let (w,h,raw)=raw_png(&p.out);assert_eq!((w,h),(1024,19));
        for row in raw.chunks_exact((w*4+1)as usize){assert_eq!(row[0],0);assert!(row[1..].chunks_exact(4).all(|v|v==[0xab,0xcd,0xef,255]));}
    }
}
