# 小地图（nclr_minimap）

NCLR / Horizon 客户端模组：角落小地图、全屏世界地图、路点（标点）与标点传送。

- id: `nclr_minimap`，显示名：小地图
- 当前版本：0.27.12
  - 0.11.2：全屏地图显示玩家白色箭头；小地图外框与覆盖层改挂 `render_gui_post` 低图层，成就弹窗/按键显示都在小地图之上。
  - 0.11.3：点标点可直接传送（标点菜单：传送 / 跨维度 / 删除）；修复地图传送落在空中摔死（按目标列真实高度落脚，跨维度和未加载区块先落地再修正）。

## 构建

需要 Horizon 模组 SDK，设置 `SDKROOT` 后运行 `./build.sh`。

## 0.27.0 — 原版坐标定位、跟随与距离

- 参考 [Xaero World Map 原作者更新记录](https://chocolateminecraft.com/update.php?mod_id=2) 中新增的坐标跳转控件、绑定镜头与右键距离显示。新「坐标」按钮打开原生文本框，输入 X/Z 定位当前查看维度中的地图镜头，不创建标点、不传送、不向服务器发命令。输入需有限且在世界边界内；负坐标和小数保留精准，切换档案/实际维度/关闭地图清理输入焦点和旧请求；未确认档案不能操作。大小自适应。
- 「标点」按钮使 H 的地图标点显示切换也可在触屏操作；「跟随」按钮只在实际所在维度可用，切换后按真正本地玩家位置跟随，手动拖动和坐标定位解除跟随；原 P 回到玩家保持。原版跟踪其他维度/第三方路点等未声称移植。
- 修复 0.26.1 实际右键按下提前打开菜单，导致右键拖选不会进入拖动状态的问题。普通地图右键按下开启和触屏共用的区块拖选状态，松开未拖动才弹菜单；拖动后显示真实区块范围。已有路点（面板与地图徽标）右键仍直接弹菜单。新增实际按下/放开路径回归测试。
- 普通右键/路点菜单显示与真实本地玩家的水平距离（相同实际维度）；跨维度或未知时不猜直线距离，紧凑菜单自动布局确保所有操作可用。底部世界坐标以实际维度标识、原版主世界/下界安全负数换算，离线地表不再借当前维度 Y，洞穴显示记录层 Y；自定义维度不伪称主世界。无新 ID、资产、存档格式、服务器网络权限或非原版传送行为。实机鼠标/触屏/定位仍待验收。

- 45项原生测试、8.05秒暖编译、正式HMOD和三套标准库/API/初始化/注册检查通过；16个ZIP项目CRC、10个Rust源码/图标/manifest/WASM SHA512核验通过。真机待测。

## 0.26.1 — 原版区块范围选择

- 参考 [Xaero World Map 1.23.1 原作者更新日志](https://chocolateminecraft.com/update.php?mod_id=2)：按住右键拖动地图时选中区块矩形而不是移动地图；普通右键点击和原有触控点击菜单保留，路点右键仍打开路点菜单。
- 触屏从地图菜单选择区块范围后，可用单指拖动选区，也可单点选一个区块，顶部按钮/ESC 取消。普通左键/单指拖动依旧移动地图。
- 高亮区块边界、起止区块坐标、区块数量及本地坐标提示（WASM 不开放剪贴板），负坐标使用向下取整；限定当前档案与查看维度，不创建区块领地、不发送聊天、不传送、不修改原地图记录。
- 选区仅内存操作，绘制一块裁剪矩形，缩放到大量区块不会遍历所有区块；切换档案/维度/关闭地图清除选区。
- 实机触屏与鼠标输入仍待 NCLR 游戏测试；不宣称 Parties & Claims 领地功能已移植。

## 0.26.0 — 每个实际记录维度记忆最后选定的地图档案

- 按 [Xaero World Map 原作者 1.9.0/1.10.0 更新记录](https://chocolateminecraft.com/update.php?mod_id=2) 实现手动选择模式按实际进入的维度独立记忆上次确认地图。使用原有「地图」入口及「使用地图」确认，无需新增按键；主世界、下界、末地及真实自定义维度不再共享同一个最后选择。客户端即使没触发卸载事件，只要当前玩家实际 level 维度改变，也会撤销手动确认并暂停新采集。用实际本地玩家 level 读取维度，不能使用打开 GUI 时为 false 的 playing()。
- 旧 NCLRMPF1 目录可直接读取；旧全局选择成为未单独确认维度的建议项（不会自动记录），显式保存时原子写入 NCLRMPF2，至多 64 个维度绑定。存档/服务器身份、档案 ID、区域地形、V5 检查点及路点文件路径完全不变，不重命名、删除或合并旧地图。自动沿用模式依然全局，手动模式的绑定保留。降级旧版前需备份目录，新目录格式不能由旧版解释。
- 大地图注明记录维度和正在浏览的档案；其他维度页签是当前确认档案下的历史地图，不会替另一维度自动确认写入档案；PNG 导出仍按实际浏览维度/当前档案隔离。渲染/后台采样必须校验实际 level，未确认时路点及足迹不串档。NCLR 未公开代理子服 level ID，不能识别同维度且无卸载事件的代理切服；这种情形需手动重新确认。
- 42 项原生测试全部通过，新增旧目录兼容、独立维度选择、无卸载事件撤销确认、失败写入回滚和自定义维度上限测试；正式 NCLR HMOD 检查、三套共享标准库链接、API/初始化/注册验证及 ZIP 源码/图标/版本/哈希一致性通过。实机换维度、触控及性能仍待测试。

## 0.25.0 — 导出整张已探索地图为 PNG

- 参考 [Xaero World Map 原作者功能说明](https://modrinth.com/mod/xaeros-world-map) 与 [更新日志](https://chocolateminecraft.com/update.php?mod_id=2) 的整图 PNG 导出。全屏地图第三排「导出」按钮导出当前确认的地图档案、浏览维度、地表/切片/洞穴地面高度及着色模式的**全部已记录分区**，包括已经从内存淘汰的磁盘地图和点击时待保存的像素，而不是当前屏幕截图。未知地形透明；原有坡度明暗（含跨分区）、高度、群系和光照配色复用；细采样优先于粗采样，不生成新区块、不伪造路点/玩家/足迹。
- 使用实际 NCLR data_files 的安全分页目录、原有分区文件格式与原子写入。先暂停采集并按旧逻辑落盘待保存像素，再按已探索实际边界分批检查、读取及绘制，导出期间冻结普通分区写入，检查实际分区长度及双遍内容指纹以拒绝损坏/修改；不读取其它档案/维度/层的文件内容。最多 4096 个分区（当前 SDK bulk 根文件数上限）、输出最长边 1024 像素，跨度过大自动按比例降采样，不裁掉远处记录。原地图与路点格式无修改。
- 真实 RGBA PNG，带维度、世界坐标边界及每像素格数元数据，不添加依赖。导出过程按客户端 tick 分片、有查询和绘制预算，第三排按钮再次点击或关闭地图取消，切换档案/卸载同样取消并恢复采集。完成后原生本地聊天提示实际文件名与分辨率：游戏目录 `horizon-mod-data/nclr_minimap/exports/`；每次新文件、检查大小，不覆盖旧地图或旧图片。储存不足、分区损坏/变更等明确失败，不留下截断图片，不通过网络分享。
- 38 项原生测试，包括独立 PNG 字节、CRC/Adler/透明像素、已落盘与待保存像素合并、不同档案/维度/层隔离、分页超过 256 个分区、负坐标/大跨度缩放、跨分区坡度、损坏与写入失败。实际生成的样例 PNG 又通过 Python zlib 和 Pillow 独立解码。NCLR 实机触控、导出速度及文件浏览仍需验收。

## 0.24.0 — 近期足迹

- 参考 [Xaero's World Map 官方功能说明](https://modrinth.com/mod/xaeros-world-map) 中的 Footsteps（最近走过的路径）独立实现。开启后每五个客户端 tick 读取真正本地玩家所在维度和位置，移动超过 1 格或高度变化至少 3 格才保留；最多 512 个点、最长五分钟，逐渐淡出。只画真实采样点，不把传送或换维度的跳变连成假路线，不向服务器发送数据、不扫描实体、不写入任何轨迹存档。
- 大地图依据当前浏览维度和地表/切片/洞穴层显示相应足迹；小地图复用原有北向/随视角旋转、圆形或方形投影，并在边框内裁切。缩放后同一 3 像素单元只画最新点，每帧至多 256 点，单次批量绘制，在地形上而路点与玩家箭头下。地图第三排「足迹」可立即切换并写回模组设置，关闭即清除。不同档案、玩家或新的连接不串轨迹；未确认档案/存储恢复时不记录或显示。地形、路点、V5 检查点及原内部 ID 不变。
- 32 项原生测试通过，包含实际点去重、维度/档案/玩家界线、时间/数量上限、负序时钟、非有限坐标、洞穴层过滤、圆形裁切、远距离传送不插值和屏幕绘制上限。准确画面和移动端触控仍需实机测试。

## 0.23.0 — 完整路点坐标、维度编辑与自动换算

- 参考 [Xaero World Map 作者更新记录](https://chocolateminecraft.com/update.php?mod_id=2) 的路点创建时维度自动坐标换算功能独立实现。新建、编辑路点可以直接修改 X/Y/Z、名称、颜色、图标和维度；可在主世界、下界、末地及已发现的自定义维度间选择，自动换算可关闭。自动模式按照来源/目标维度比例转换 X/Z，保留未舍入锚点避免连续来回切换产生误差，Y 始终由玩家核对/填写。NCLR 实际提供的当前维度类型 coordinate_scale 按地图档案暂存；普通原版维度尚未观察时明确使用原版默认比例，自定义维度缺少比例时保持坐标不变并提醒手动核对，不伪造服务器 level ID 或地下高度。
- 修复负坐标跨维度采用向零截断以及命令负数拼接 .5 的偏移。例如主世界 X=-1 换算下界为 -1 格而不是 0；块 -1 的正确中心为 -0.5，传送和后续落脚修正采用同一坐标。拒绝超出世界边界或无效的维度命令。
- 路点文件格式仍向前兼容，数值保存到六位小数；所有编辑保留原子写入和档案隔离，输入无效时保留编辑内容。自适应对话框在 240×180 至桌面布局中所有控件均位于屏幕内，支持键盘和触控，保存或取消会释放焦点。真机触控、实际自定义维度与传送仍需验证。27 项原生测试通过。逐维度独立地图档案及真正服务器 level ID 仍未实现；NCLR 的 ClientServer 只有存档文件夹/服务器地址/显示名，不能猜测代理子服 ID。

## 0.22.0 — 真实洞穴地面投影

- 参考 [Xaero 原版洞穴地图及地形坡度更新](https://chocolateminecraft.com/update.php?mod_id=2) 独立实现地下地形显示，而不是将所有实心截面涂成一整块。地图按钮依次切换地表 → 洞穴地面 → 精确切片 → 地表；新下界地图默认洞穴地面。已保存的旧模式不自动改变。自动/手动 Y 仍按维度分别保存。
- 每个已加载列从选定 Y+3 到 Y-12（限制在真实维度建造高度）寻找第一块暴露在真实空气下、有地图色的方块；不将无地图色的玻璃等误认为空气，整个列实心或没有可见地面时留空，未加载列则保留待重试。批量读取每次最多 8×16 个方块，使用实际洞穴地面高度、邻列坡度、地下群系及脚下上方真实光照；从现有后台记录和全屏队列共用。地面路点默认记录实际脚部 Y，不将未知地面视为已确认的落脚点。
- 独立模式 2 区域文件，不覆盖旧切片或旧地表；NCLRMAP5 检查点可读 V2/V3/V4，旧程序不能读 V5。备份地图存档后升级。
- 本实现为有限高度的本地洞穴投影，并非 Java 原版全部洞穴层、多楼层合并或外部地图格式。21 项原生测试通过，真实移动端洞穴渲染、地图加载速度、光照表现及触控仍需验收。

## 0.21.0 — 各维度独立洞穴层

- 按 [Xaero World Map 官方功能说明](https://modrinth.com/mod/xaeros-world-map) 独立实现：主世界、下界、末地及自定义维度可分别保存地表/洞穴切片、固定 Y 或自动 Y（8 格一档）。下界默认自动洞穴切片，主世界和末地默认地表；离线维度显示上次高度，不读取玩家在另一维度的高度。切换回地表不会删除地下记录。
- 后台采集与全屏地图使用同一图层键，浏览其他维度时仍限频记录实际探索的维度；其他维度的地图菜单不再借用当前世界的落脚高度和群系。
- 检查点升级为 NCLRMAP4，向前读取 NCLRMAP2/3，保留原区域文件、路点、地图档案、待保存像素和原内部 ID。旧程序不能读取升级后的 V4 检查点，备份存档后测试；不自动丢弃错误数据。
- 本版地下显示仍为固定 Y 切片，而非 Xaero 完整洞穴地形投影。18 项原生测试通过；实际 iOS 画面和性能待验收。

## 0.20.0 — 多地图档案与手动选择
- 原版 [Xaero World Map 官方说明](https://www.curseforge.com/minecraft/mc-mods/xaeros-world-map) 的多地图/手动选图机制：大地图左侧「地图」按钮可浏览最多 32 个命名档案，选中并确认、创建或重命名。适合同一服务器 IP 的大厅、生存和其他子服。默认档案保留旧世界键和已有地图，新档案用稳定数字 ID 区隔所有维度的地形和路点，不按名字创建磁盘路径，没有删除操作。
- 创建新档案默认开启「每次确认」模式；加入/重连/客户端换层时暂停背景地图采集，直到确认当前档案，避免把另一片地图写入旧记录。也可以切回「自动沿用」上一次选定档案。客户端换到同维度 ID 且不触发 level unload 的服务器插件仍需要玩家手动重选；NCLR 本实现是整组维度档案，不声称已支持 Java 原版逐维度独立地图、服务器协商 level ID 或 World Spawn 自动选图。
- 切换前先原子保存旧档；地图列表写失败保持旧选择。未确认时小地图显示提示，大地图允许打开选图菜单。新增列表回滚、ID隔离、名称校验、移动端弹窗布局测试；16 项原生测试，真机触控表现尚待验证。

## 0.19.0 — 地图存档安全与路点写入
- 世界切换每 tick 核对真正的存档/服务器身份；尚未明确身份或旧档保存失败时暂停新地形采集，绝不把新世界写进旧文件。正常离开/关闭地图/退出客户端使用原子 NCLRMAP3 检查点，只保存尚未写入分区的新像素与视野信息。下次恢复时先重放，再允许新的采样，避免旧检查点覆盖更新数据；写入速率与待处理像素受限。突然强制杀进程、设备断电、磁盘异常时，未得到成功写入确认的瞬时地图仍可能丢失。
- NCLRMAP2 旧快照保留原文件；正确读取所有实际层数（包括暂存的 8 层）和小量有色像素；只迁移缺失的旧像素、不覆盖已更新的分区。在分区读取失败或损坏时不覆写该文件。
- 标点新增、编辑、换图标、删除均先成功原子写入对应存档，再更新显示，失败时保留旧记录；未知世界或读取错误不显示上一世界的标点。0.16 及更早的无明确归属全局路点文件保留原样，不自动分配到任意世界。
- 原有探索记录、原版式标点搜索/导航与跨维度查看功能不变。新增保存失败回滚、检查点重放、历史层数、未知归属与存档隔离的回归测试。真机帧率、正常/异常退出表现仍需测试。

## 0.18.0 — 世界地图探索与标点管理
- 不打开大地图也记录玩家探索的已加载区块；分层限流后台采样，旋转刷新附近已探索地形。
- 64×64网格分区文件按世界/服务器、维度、采样层与高度独立保存，近处缓存淘汰只移除已落盘的远区域；按视野恢复历史分区，旧NCLRMAP2快照迁移时不会覆盖更新的分区像素。
- 标点面板跨维度列表、名称/维度/坐标搜索、滚轮和触屏翻页、定位到标点但不执行传送，保留显式传送菜单。
- 基于官方 [Xaero World Map](https://www.curseforge.com/minecraft/mc-mods/xaeros-world-map) 的公开功能描述独立实现，不复制它的代码或资源；当时尚未实现多地图实例手动管理、完整外部地图文件导入与渲染风格细节；多地图档案自 0.20.0 起提供。

- 修复长存档名称截断稳定后缀导致的地形缓存串档：完整世界键散列命名，只有明确不截断的旧文件能迁移；无法确认归属的旧文件保留原样。

## 0.27.1 - Xaero F1 clean map

Author changelog: https://chocolateminecraft.com/update.php?mod_id=2 (F1 hides/unhides world map GUI). F1 now hides map controls, status bar, compass, popups and waypoint editing hit targets while preserving the full-screen terrain, optional overlays, player and waypoint markers. Panning/zoom and close still work; hidden editing keys/right-click menus cannot act. Touch F1 button enters the same clean mode with one visible restore button, while physical F1 is chrome-free. Restore resets only ephemeral input widgets, not map archive, waypoints or view.

Tests: 46/46 native; 13.59s WASM; official HMOD, 3 stdlibs, API/init/registration; 16 ZIP entries CRC, ten Rust files/manifest/icon/lock match. SHA256 9516710bb33a28a41d5ef0827a0b5af25ec4be0f26a2c86a83f5ee7960b125b1. iOS F1 delivery/touch behavior and screenshot appearance still need real testing.

## 0.27.2 - Xaero independent new-area and existing-area recording switches

Original author changelog b1.3 (August 30, 2016), https://chocolateminecraft.com/update.php?mod_id=2: independently stop loading new chunks, stop updating explored chunks, or both. The NCLR map stores sampled terrain pixels rather than Java's original chunk images. Options > Mods now exposes independent persistent world-map exploration and refresh switches. New exploration governs both background and open world-map scans; known-pixel refresh is only a small, bounded pass over existing nonzero recorded terrain at the actual player's location and correct recording dimension, including while viewing the live fullscreen map. The fullscreen acquisition pass is not duplicated. Both disabled means no new map probes; existing map region files remain readable and browsable, cross-resolution display still uses recorded samples, and outstanding dirty writes still persist. Disabling acquisition does not erase data, change archive, waypoint, minimap display or layer format. Device options and actual archiving behavior still require testing.

48/48 native tests passed, including all four recording policy combinations, fullscreen no-duplicate behavior, and excluding pixels already recorded after disk restore from the acquisition queue.

## 0.27.10 — 磁盘优先世界地图

- 保留原本 NCLRTIL1 64×64 持久化分区、世界/维度/档案/采样层隔离和原检查点。打开地图按当前位置优先读取真实磁盘数据，每帧最多四分区、在区间检查 6ms 时间预算；不再每读一个分区就重建整屏采集队列。其他缩放层仅作显示回退。磁盘已记录像素不重新探测，缺失且确认磁盘可读的区块才采集。读取失败不会当作空白区覆盖；恢复后继续采集，其他区域不受影响。合并普通分区写入，每四 tick 写一次，恢复及积压时仍逐 tick 写入。保留有限 RAM 层和区域淘汰、损坏重试和退出检查点。设备实际读取速度仍需实测。

## 0.27.11 — 加速真实新地形采集

- 使用 NCLR 已有 client_column_map_colors / client_surface_columns 原生批量接口，地表批次16→128，单帧上限128→512、批次间8ms预算；独立洞穴模式保持小批次/5ms保护。使用 client_block_states 批量读取指定层、缓存重复状态。根据 level_chunk_deltas 真实已加载区块列表优先排队，不探测尚未到达的区块；有真实新区块时及时更新，负坐标和任意缩放采样网格稳定。未能获取新接口时回退原安全探测路径。后台记录每2tick、真实地表近区范围80→160格，仍依赖真实加载区块和磁盘优先查询；旧地形存档格式、内存与写盘保护保持。真机吞吐率仍需测试。

## 0.27.12 — 渲染距离限制及生物头像雷达

- 新采集范围依据实际 client graphics_options.render_distance，最高8区块半径；与真实已加载区块列表取交集，历史磁盘区域仍可浏览，未知处黑色。屏幕地图格上限从15万降至4.8万以控制绘图负载。旧档案安全和磁盘格式保留。
- 小地图和全屏地图使用真实附近实体原生批量快照，每5tick更新、查询最多128、保留最近64；小地图同地形旋转/缩放、方圆裁剪、重叠限制、最多40标记。常见原版生物使用当前资源包实体原始贴图头部UV（验证PNG尺寸与HD比例），玩家用原版通用头像（实际 SDK 不提供附近玩家 UUID 对应关系）。未知生物/纹理缺失用阵营色点，非活体不伪装为生物，掉落物及死亡点保留点位。头像与位置不入存档、按维度清除。未实现所有变种及专属模组头部贴图，设备实际速度和视觉待测。

### 0.27.13
- 世界地图只显示完整逐列记录的区块，拖动不降低精度，不再用旧粗粒度区块填充。未完整记录的区域显示黑色。
- 生物雷达默认仅显示地表生物，世界地图「生物」菜单支持分类与单独种类筛选。足迹改为白色连续线，跨维度与传送断开。

### 0.27.14
- 雷达使用引擎原版实体模型的正面多边形UV与对应实体纹理，不再硬编码猜测裁切位置；叠加真正的眼睛/头部层，未知实体不冒充其他生物。

### 0.27.15
- 新探索范围最多4区块；真实64×64像素区域纹理缓存，未完整区块纯黑、拖动缩放复用同一纹理；磁盘与动态纹理上传转入分批 tick。旧地图档案保持兼容。

### 0.27.16
- 修复动态纹理尚未上传时整个世界地图黑屏。完整区块始终通过有界CPU缓存绘制，GPU纹理就绪后接管；优先纹理tick，保留4区块采集限制与纯黑未知区域。
