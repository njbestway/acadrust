# acadrust DWG 能力边界审核与 AutoCAD 功能差异化分析报告

> 审核对象：acadrust 0.6.9（njbestway fork，含 upstream 最新合并）
> 审核方法：全量代码取证（非文档转述），所有结论均标注证据文件；与 AutoCAD 的对比基于 DWG 公开规范（ODA spec）与 AutoCAD 2018–2027 实际行为
> 报告日期：2026-12

---

## 1. 执行摘要

**总体结论：acadrust 在"格式层"和"数据层"已达到开源 DWG 库的第一梯队水平，版本覆盖直达最新 AutoCAD（AC1032）；核心差距集中在"语义执行层"——即 AutoCAD 打开图纸后会"动"的那部分能力（动态块求值、约束求解、字段高级求值、外部参照绑定、3D 建模内核）。**

一句话定位：**它是一个优秀的 DWG"数据引擎"，但还不是 DWG"行为引擎"。**

| 能力层 | 成熟度 | 说明 |
|---|---|---|
| 文件格式层（版本/压缩/纠错/编码/安全/容错） | ★★★★★ 9/10 | R11/12→2018+ 全版本原生读写，密码解密、Reed-Solomon、~40 代码页、failsafe |
| 实体数据层（48 种 EntityType） | ★★★★☆ 8.5/10 | 常用 2D/3D 实体全覆盖，未知实体无损透传；缺 POINTCLOUD/CAMERA/SUN 等 6 类 |
| 对象/表格层（37 种 ObjectType） | ★★★★☆ 8/10 | 动态块/约束/字段/注释性数据模型完整，但多为"保存态"而非"执行态" |
| 自定义类（AEC/Civil 3D/Map 3D） | ★★★★☆ 8/10 | 罕见亮点：Civil 3D 几何解读+构建、AEC 类型化编辑；Map 3D 仅目录化保存 |
| 语义执行层（求值/求解/绑定） | ★★★☆ 5/10 | **仍为最大短板**：约束无求解器；已补：xref 解析/绑定 v1（P0-1）、动态块核心动作求值 v5（P0-2，含动作选择集、Array、Lookup 查表与 PolarStretch 距离驱动子集）、explode 快速路径语义统一（P0-3）、字段刷新管线 v1（P0-4，求值引擎本就完备） |
| 3D 建模内核 | ★★ 2.5/10 | ACIS 数据解析/写出/基本体构建/面片化，无布尔/拉伸/扫掠等建模运算 |
| 渲染与导出 | ★★★★ 7.5/10 | 显示编译器+wgpu+全视觉样式+GLB+网格 interchange；underlay 依赖宿主资源 |
| 工程质量（测试/审计/诊断） | ★★★★★ 9/10 | ~200 测试文件、ACAD/BricsCAD 双验证 harness、结构化审计与修复报告 |

**对 GIS/图纸数据化场景（本 fork 的主用途：DWG→GeoJSON/MVT）而言，数据层能力已基本够用。本次审核后已落地：explode 快速路径语义统一（P0-3）、xref 几何绑定（P0-1 v1，`--resolve-xref`）、动态块核心动作求值（P0-2 v5，`--eval-dynamic`）、字段刷新管线（P0-4 v1，`--eval-fields`）——阶段一 P0 全部完成。仍影响成果质量的是：动态块 PolarStretch 旋转分量、HATCH/标注语义展开、约束求解（见 §10.3、§11）。**

---

## 2. 审核范围与证据方法

- 版本/流层：`src/io/dwg/dwg_version.rs`、`file_headers/*`、`compression.rs`、`reed_solomon.rs`、`crc.rs`、`checksum.rs`、`security.rs`、`size_limits.rs`、`preview.rs`、`r12/*`
- 实体层：`src/entities/mod.rs`（EntityType 枚举 48 变体）、`src/entities/*`（49 文件）、`unknown_entity.rs`、`proxy_graphics.rs`
- 对象层：`src/objects/mod.rs`（ObjectType 枚举 37 变体）、`dynamic_block.rs`、`associative.rs`、`src/fields.rs`、`src/document/dynamic_properties.rs`
- 类层：`src/classes/{arch,civil,map3d.rs}`、`src/io/dwg/dwg_stream_readers/classes_reader.rs`、`object_writer/native_architecture.rs`
- 3D：`src/entities/acis/{parser,sab,types,writer,primitives}.rs`（合计 ~390KB 源码）
- 读写器：`dwg_stream_readers/object_reader/{entities,objects,tables,associative,dynamic_block,field,class_object}.rs` 及 writers 对称模块
- 验证资产：`tests/`（~200 个测试文件）、`tests/roundtrip.rs`（6 版本矩阵）、`src/docs/ac1009_support.md`（ACAD 2027 AUDIT 零错误记录）、`examples/{entity_atlas,gen_all_entities_all_versions,r12_native_fixtures}.rs`
- fork 增量：`src/bin/{dxf2json,dxf2json-server}.rs`、`src/mvt/*`、`examples/dxf2mvt.rs`

---

## 3. DWG 格式层能力审核

### 3.1 版本支持矩阵（读写均为原生路径）

| 文件码 | 年代 | DWG 读 | DWG 写 | 证据 |
|---|---|---|---|---|
| AC1009 | R11/R12 | ✅ | ✅（有 documented 限制） | `r12/*` 独立读写器；`src/docs/ac1009_support.md` |
| AC1012/AC1014 | R13/R14 | ✅ | ✅ | `dwg_version.rs:47`（AC12 链） |
| AC1015 | 2000 | ✅ | ✅ | `file_header_ac15.rs` |
| AC1018 | 2004 | ✅ | ✅ | `file_header_ac18.rs`、`decompressor_ac18.rs` |
| AC1021 | 2007 | ✅ | ✅ | `file_header_ac21.rs`、`compressor_ac21.rs` |
| AC1024/AC1027/AC1032 | 2010/2013/2018+ | ✅ | ✅ | `dwg_version.rs:51`（AC24 链）；roundtrip 测试覆盖 R2000–R2018 |

**关键事实：AutoCAD 2018 直至 2027 仍使用 AC1032 格式**（`ac1009_support.md` 中验证 harness 即在 ACAD 2027 上运行）。因此"与最新 DWG 的格式差距"为零——差距不在容器版本，而在容器内对象的语义深度。

### 3.2 格式层高级能力

| 能力 | 状态 | 证据 |
|---|---|---|
| 2004+ 系统页/数据页压缩（LZ77 变体） | ✅ 读写 | `decompressor_ac18.rs`、`compression.rs` |
| 2007+ 压缩 + Reed-Solomon 纠错 | ✅ | `compressor_ac21.rs`、`reed_solomon.rs` |
| CRC / 校验和 | ✅ | `crc.rs`、`checksum.rs` |
| 密码保护 DWG 解密（AcDb:Security，MD5+RC4） | ✅ 读侧 | `security.rs`（clean-room，ODA spec + RFC1321） |
| 密码保护 DWG **加密写出** | ❌ | writer 无 `security::` 调用（grep 0 命中） |
| 数字签名（AcDb:Signature） | ❌ | grep 0 命中 |
| ~40 种代码页（pre-2007 中文/日文等） | ✅ | `io/dxf/code_page.rs`、`shift_jis_yen_issue_209` 等测试 |
| R2007+ UTF-16 / 旧版 CIF 转义 | ✅ | `legacy_cif_escape_content.rs`、`utf8_escape_content.rs` |
| 预览图（BMP/WMF/PNG）提取 | ✅ | `preview.rs` |
| failsafe 容错 + 结构化诊断 + 恢复报告 | ✅ | `io/recover.rs`、`ReadStats.diagnostics` |
| 恶意/损坏文件尺寸防护 | ✅ | `size_limits.rs`（系统页 16MiB/数据页 4MiB/_section 默认 1GiB 可配） |
| 并行读写（rayon，可限流） | ✅ | `parallel.rs`、`shard_plan.rs`；WASM 自动串行 |
| 句柄映射/跨段引用重建 | ✅ | `handle_reader/writer.rs`、`dwg_reference_type.rs` |
| 文件依赖清单（FileDepList：xref/字体/打印配置） | ✅ 读写 | `file_dependencies.rs`、`xref_file_dependencies.rs` 测试 |
| R12 JUMP 遍历/复合实体重组 | ✅（有限制） | `r12/traversal.rs`；block-owned extra streams 未经原生验证（docs 明示） |

**格式层结论：除"写侧加密"与"数字签名"外，AutoCAD DWG 容器的全部底层机制均已覆盖，且容错/安全防护超出多数开源同类。**

---

## 4. 实体层覆盖审核（48 变体 vs AutoCAD 实体全集）

### 4.1 已覆盖（按功能分组）

| 分组 | 实体 | 深度备注 |
|---|---|---|
| 基础 2D | Point/Line/Circle/Arc/Ellipse/Ray/XLine/Solid/3DFace/Shape/Trace(Solid) | 完整字段+变换 |
| 多段线 | Polyline(2D/3D)/LwPolyline/PolyfaceMesh/PolygonMesh | 宽度负值压缩编码正确（读写对称已验证）；顶点元数据/层保留 |
| 文本 | Text/MText/AttributeDefinition/AttributeEntity | MTEXT 控制码/分栏/嵌入对象/段落间距；字体 SHX/TTF |
| 样条/螺旋 | Spline/Helix | 节点/阶数/拟合点/参数化，pre-2013 闭合拟合修复 |
| 标注 | Dimension（Linear/Aligned/Angular/Diameter/Radius/Ordinate/ArcLength/LargeRadial 全 8 型）/Leader/MultiLeader/Tolerance | 标注样式、注释性、弧长标注测试 |
| 填充 | Hatch（含 MPOLYGON 映射，`OBJ_MPOLYGON→Hatch`） | 边界路径/图案/实心/渐变字段；even-odd 规则 |
| 块 | Insert（含 MINSERT 阵列/属性）/Block/BlockEnd/Seqend | 嵌套展开、循环检测、深度上限 64 |
| 表格 | Table（ACAD_TABLE） | 单元格样式/块行列覆盖/合并 |
| 网格/3D | Mesh/Solid3D/Region/Body/Surface（Generic/Plane/Extruded/Lofted/Revolved/Swept/NURBS） | ACIS SAB/SAT 数据、wireframe、history |
| 图像/底图 | RasterImage/Underlay（PDF/DWF/DGN 引用）/Wipeout/Ole2Frame/OlePresentation | 裁剪边界/显示标志/OLE 复合文件 |
| 布局/视图 | Viewport（纸空间多布局）/ViewBorder/SectionSymbol(SECTIONLINE)/Light | 视口裁剪/角度/着色/网格标志测试 |
| 中心线 | CenterLine（XDATA 关联元数据） | 以普通线渲染+保留再生数据 |
| 兜底 | Unknown（原始字节无损透传）/ProxyGraphics（类型化 metafile 解码）/Extended/Embedded | **同版本保存不丢数据**；proxy 图形可渲染 |

### 4.2 缺失实体（AutoCAD 有、acadrust 无类型化支持，grep 0 命中）

| 缺失实体 | AutoCAD 用途 | 当前后果 | 影响面 |
|---|---|---|---|
| **POINTCLOUD / POINTCLOUDEX** | 激光扫描点云（.rcp/.rcs） | 落入 Unknown 透传：同版本保存不丢，但无类型化访问、无渲染、GIS 导出为空 | 测绘/扫描改造项目 increasingly 常见 |
| **SECTIONOBJECT（活剖面）** | 三维实时剖切面 | Unknown 透传；剖面几何不可得 | 3D 出图流程 |
| **CENTERMARK** | 圆心标记（关联式） | Unknown 透传（CENTERLINE 已有，CENTERMARK 缺） | 机械图常见 |
| **CAMERA / SUN** | 相机/日光（渲染与动画） | Unknown 透传 | 仅影响渲染场景 |
| **GEOPOSITIONMARKER** | 地理位置标记（ lat/lon 标注） | Unknown 透传（GeoData 对象已有，标记实体缺） | GIS 配准图纸 |
| **CoordinationModel（NWD/NWC）** | Navisworks 协调模型 | Unknown 透传 | BIM 协同 |

> 注意：由于 UnknownEntity 的无损透传设计（`unknown_entity.rs`：DWG 整条 merged-stream 记录 + 原始类型码原样写回），**缺失实体不会导致"保存后图纸损坏"**——这是 acadrust 相对多数开源库的关键安全优势。缺的是"理解与利用"，不是"保存"。

---

## 5. 对象/表格层审核（37 种 ObjectType）

### 5.1 表格（symbol tables）

Layer/Linetype/Style/DimStyle/View/UCS/VPort/BlockRecord/AppId/VX 全支持；另有：
- **PlotStyleTable（CTB/STB）**：60 字节头+zlib 文本体解析（`plot_style.rs`），线宽索引修复（issue_73）
- **LayerState**：ACAD_LAYERSTATES 字典 XRecord 原生读写（`layer_state.rs`）
- **ScaleList/注释性比例**：Scale 对象 + ObjectContextData
- **BookColor**（色簿）、**VisualStyle**（全内置视觉样式配方）、**Material**（材质+XRecord 扩展）

### 5.2 关键对象深度分析（重点：数据态 vs 执行态）

#### (a) 动态块 —— 数据完整，**求值引擎已落地 v5 核心子集（含动作选择集、Array、Lookup 查表与 PolarStretch 距离驱动子集）**（P0-2，原为无求值）
- 数据模型：`objects/dynamic_block.rs` 完整镜像参数/夹点/动作/求值历史（BlockEvalValue、BlockVisibilityParameter 等）
- 读写：`object_reader/dynamic_block.rs` + writer 对称，含 Block Properties Table（不支持的值类型会显式报错，`dwg_writer.rs:429`）
- **只读投影**：`document/dynamic_properties.rs` 第 1–2 行明示：
  > "Read-only projection of dynamic definition parameters and saved insertion state. **This does not evaluate actions or mutate geometry.**"
- **执行态（P0-2 v5 已补）**：新增 `document/dynamic_block.rs` 的 `CadDocument::evaluate_dynamic_block(insert, params)`，从定义几何 + 保存态参数重算 INSERT 几何，覆盖 Visibility + Stretch/Move/Rotate/Scale/Flip/Array/Lookup/PolarStretch（距离驱动）；Move/Rotate/Scale/Flip 按动作选择集（dependencies 中的定义实体句柄）作用，驱动参数经求值图边反向遍历解析；Array 复用 MINSERT 网格按驱动参数展开选择集；Lookup 查表按标签匹配行、经 `eval.node_id` 映射把数值列写入被驱动参数（Linear/Rotation/Point/XY/Polar），预 pass 先于几何动作执行；PolarStretch 距离驱动子集按极矢量差拉伸 bindings 顶点并刚性移动 handles（角度改变态旋转分量未建模，显式 Unsupported）；opt-in 开关 `CadDocument::dynamic_block_evaluation`（默认 false）+ `dxf2json --eval-dynamic`。详见 §12 阶段一第 3 项。
- 剩余后果：默认路径与 PolarStretch 旋转分量等未覆盖动作仍返回**上次保存时的几何**；无实体选择集记录的动作回退整块作用并计入 `whole_block_actions`（见 §10.3 第 5 条）。

#### (b) 几何/尺寸约束 —— 类覆盖广，**无求解器**（P1 差距）
- 已解码约束类（`object_reader/associative.rs`）：Coincident/Collinear/Concentric/EqualCurvature/EqualDistance/EqualLength/EqualRadius/Fixed/Midpoint/Normal/Perpendicular/PointCoincidence/PointCurve/Symmetric/Tangent/Angle(含3点)/Parallel/Horizontal/Vertical/Distance/RadiusDiameter —— **2D 参数化约束全集基本齐**
- 受约束几何：ConstrainedCircle/Arc/Line/BoundedLine/Ellipse/BoundedEllipse/Spline/Point/ImplicitPoint/RigidSet
- 关联动作体：12 种曲面动作（Plane/Extruded/Lofted/Network/Offset/Revolved/Trim/Blend/Patch/Fillet/Swept/Chamfer）+ 标注动作（Aligned/Ordinate/Rotated/MLeader）+ AssocNetwork/Dependency/ValueDependency/GeomDependency
- **无约束求解器**（全库 grep 无 solver；civil 的 solve 是路线/纵断领域算法，非参数化约束求解）
- 后果：约束图纸可无损保存、可读取约束关系，但**修改几何后不能自动维持约束**（AutoCAD 的 parametric 核心）。

#### (c) 字段（Field）—— 求值引擎完备，**刷新管线已接线**（P0-4 已完成；原描述过时，本次取证修正）
- `src/fields.rs`（~4600 行）：DIESEL 宏语言 + AcVar 命名字段 + 纯日期数学，确定性 FieldContext（宿主注入时钟/用户/环境）
- **取证修正**：原报告称"不支持 AcExpr/AcObjProp"已过时——代码实际已支持 `AcExpr`（表格公式/嵌套操作数）、`AcObjProp`（面积/长度/半径/周长/块属性/TextString/UCS 坐标等）、`AcVar CustomDP.*` 自定义文档属性、`AcCount`、`AcSm` 图纸集字段；未知求值器/缺失对象才返回 None 保留缓存
- **真正的缺口（P0-4 已补）**：`fields::resolve` 此前无任何生产路径调用（仅测试），导出文本永远冻结在保存态。现新增 `CadDocument::refresh_fields(ctx) -> FieldRefreshReport`（逐宿主重算 MTEXT/TEXT/ATTDEF/INSERT 内联 ATTRIB 的缓存文本，失败保留缓存）+ `dxf2json --eval-fields`（opt-in，宿主 Context 仅提供壁钟）
- v1 边界：只写回宿主文本，FIELD 对象自身的缓存值保持存储态（AutoCAD 打开时按 FIELDEVAL 自行重算）；表格单元格经 `resolve_handle` 单独入口，不在批量刷新内

#### (d) 注释性（Annotative）—— 完整 ✅
ObjectContextData（多比例上下文）+ AcadAnnotative EED 编解码（`annotative_eed.rs`）+ Scale 对象 + 旋转/编码器测试。

#### (e) 外部参照（XREF）—— 记录完整，**无解析/绑定**（P0 差距）
- 已有：BlockRecord 的 xref 标志/路径、FileDepList 读写、xref 块往返测试、xref 线型本地化
- **没有**：外部 DWG 加载、几何绑定（bind/insert）、按需加载、xref 裁剪边界求交
- `explode_from_document_inner` 显式拒绝 xref（`is_xref/is_xref_overlay/is_external/xref_path` 检查）
- fork 的 `--merge-xref` 仅做**图层名归并**（"name @ N"→base），不绑定几何
- 后果：总装/协同图纸中 xref 部分的几何在 GIS 导出中**整体缺失**。

#### (f) 其他对象
Dictionary/DictionaryWithDefault/XRecord/Group/MLineStyle/ImageDefinition(+Reactor)/UnderlayDefinition/PlotSettings/MultiLeaderStyle/TableStyle/SortEntitiesTable/DictionaryVariable/SpatialFilter/RasterVariables/WipeoutVariables/GeoData（地理配准）/DgnLineStyle/PlaceHolder/RegisteredClass/ProxyObject（透传）/ClassObject/DataObject —— 均类型化读写。
- **SheetSet（DST）**：`sheet_set.rs` 基于字典/XRecord+字段 ✅
- **VBA 工程**：`vba.rs` OLE 复合文件流解析 ✅（只读保存）

---

## 6. 自定义类层（AEC / Civil 3D / Map 3D）—— 差异化优势

这是 acadrust 相对 ODA 之外多数开源库的**罕见亮点**，审核确认其深度真实存在：

| 类族 | 能力 | 证据 |
|---|---|---|
| **ACAD Architecture（AEC）** | 墙/门/窗/楼梯/空间/楼板/幕墙/结构构件 + 样式/显示对象；**类型化编辑**（改参数同步更新缓存图形）；多视图块（MVBLOCK）定义与引用构建；不支持的布局显式拒绝（ArchEditError） | `classes/arch/{entity,create,decode,geometry,host,setters}.rs`、`API.md`、`native_architecture.rs` writer |
| **Civil 3D（AECC_*）** | 路线/纵断/TIN 曲面/走廊/地块/场地/COGO 点/测量图/管网(重力+压力)/放坡/交叉口/采样线/横断面+ bands；**几何解读**（从类体读坐标/曲线）；**create 模块可构建**（alignment/corridor/network/grading/intersection…）；零件目录(partcatalog)与 PKT 子装配包解析 | `classes/civil/*`（60+ 文件）、`rt_data_*`/`rt_infra_*` 往返测试、CHANGELOG 0.6.9 测量图细节 |
| **Map 3D** | 显示管理/要素源类**目录化**（DMMAPMANAGER 等），raw 保存不解读 | `classes/map3d.rs`（明示 "no graphics; raw objects"） |
| 未知自定义类 | RegisteredClass + ProxyObject/ProxyGraphics 透传，同版本保存无损 | `registered_class_proxy.rs` 测试 |

**边界**：AEC/Civil 的"编辑"仅限已解码参数；类体中未映射部分按 recorded runs 原样保存（bit-for-bit），**跨版本保存不保证**（opaque body 仅 same-version 承诺）。Civil 3D 的"动态更新链"（走廊随路线/曲面重算）不存在——与动态块同理，是数据引擎而非行为引擎。

---

## 7. 3D 能力审核（ACIS 数据层 vs 建模内核）

### 7.1 已有
- **SAT 解析/写出**：ACIS 1.5–21+（版本 400–21800），B-rep 拓扑（body→lump→shell→face→loop→coedge→edge→vertex）+ 几何（曲面/曲线/点/变换）（`acis/parser.rs`、`writer.rs`、`types.rs` 155KB）
- **SAB 二进制**：85KB 解析器，含双指数/字面量字符串等边界测试
- **基本体构建器**：box/wedge/pyramid/cylinder/cone/sphere/torus/planar_body（`primitives.rs`）
- **实体历史**（solid_history）、wireframe、silhouette
- **面片化**：B-rep→三角网格（含裁剪曲面），供渲染与 GLB 导出（CHANGELOG 0.6.9）
- **曲面类型**：Generic/Plane/Extruded/Lofted/Revolved/Swept/NURBS 的数据模型 + 关联动作体记录

### 7.2 缺失（P2，战略级）
- **无建模运算内核**：布尔（并/差/交）、拉伸/旋转/扫掠/放坡成体、倒角/圆角、抽壳、剖切——全库无对应实现（grep 证实）
- 即：**能"读懂/写出/渲染"3D 实体，不能"创建/修改"3D 实体**（基本体构建除外）
- AutoCAD 的 ShapeManager（ACIS 授权内核）能力完全缺位；这是商业内核壁垒，开源路线需自研 B-rep 布尔或绑定 truck/OCCT（见 §12 路线）

---

## 8. 渲染 / 导出 / GIS 管线

| 能力 | 状态 | 备注 |
|---|---|---|
| 显示编译器（render feature） | ✅ | 文档→相机无关 Scene；解析视觉样式/层色/线型/块插入 |
| wgpu 渲染器（gpu feature） | ✅ | 全部内置视觉样式（wireframe/hidden/shaded/realistic…），原生+WASM |
| 字体 | ✅ | SHX/TTF + 内置单线字体兜底（assets/fonts/acadrust.shx） |
| GLB 导出（export feature） | ✅ | 每层材质/XDATA 材质名/跳过报告；split 沿平面切分融合实体 |
| 网格 interchange（import feature） | ✅ | STL/OBJ/FBX/COLLADA/glTF 双向 |
| Underlay 渲染 | ⚠️ 部分 | 需宿主提供外部文件（read_resource）；DWF/DGN 路径；**无内置 PDF 光栅化**；文件缺失→skipped 报告 |
| Proxy 图形渲染 | ✅ | 类型化 metafile 解码（proxy_graphics） |
| **fork：DWG→GeoJSON** | ✅ | dxf2json bin：HATCH 实心/图案属性、Dimension 全变体、Arc 缓存展开（性能优化） |
| **fork：DWG→MVT** | ✅ | src/mvt（clipper/encoder/tile）+ dxf2mvt |
| **fork：HTTP 服务** | ✅ | dxf2json-server（axum，server feature） |

---

## 9. 与 AutoCAD 底层功能逐项差异化对比总表

图例：✅ 对等 / 🟡 数据级支持（保存态） / ⚠️ 部分 / ❌ 缺失

| # | AutoCAD 底层功能 | acadrust 现状 | 差距等级 |
|---|---|---|---|
| 1 | DWG 容器 R13–2018+（AC1032）读写 | ✅ 原生全版本 | 无 |
| 2 | R11/R12  legacy 读写 | ✅（extra-stream 布局未原生验证） | 低 |
| 3 | 2007+ 压缩/纠错/系统页 | ✅ | 无 |
| 4 | 密码保护打开 | ✅ 解密 | 无 |
| 5 | 密码保护保存 / 数字签名 | ❌ | 中 |
| 6 | 代码页/Unicode/SHX 大字体 | ✅ ~40 代码页 | 无 |
| 7 | 实体全集（2D  drafting） | ✅ 48 变体 | 无 |
| 8 | POINTCLOUD 点云 | ❌（Unknown 透传） | **高** |
| 9 | CAMERA/SUN/GEOPOSITIONMARKER | ❌（透传） | 低 |
| 10 | SECTIONOBJECT 活剖面 / CENTERMARK | ❌（透传） | 中 |
| 11 | 协调模型（NWD） | ❌（透传） | 低 |
| 12 | 动态块参数/动作/可见性**求值** | 🟢 v5 核心子集可求值（Visibility/Stretch/Move/Rotate/Scale/Flip/Array/Lookup/PolarStretch 距离驱动），PolarStretch 旋转分量（角度改变）等显式 Unsupported | **高** |
| 13 | 块属性/字段提取（ATTEXT/DATAEXTRACTION） | ⚠️ 属性可读，无提取管线 | 中 |
| 14 | 2D 参数化约束**求解** | 🟡 约束数据完整，无求解器 | **高** |
| 15 | 关联标注/关联阵列/关联路径阵列 | 🟡 动作体记录，无重算 | 中 |
| 16 | 字段（DIESEL/AcVar） | ✅ 确定性求值 | 无 |
| 17 | 字段（AcObjProp/AcExpr） | 🟢 引擎已支持，`--eval-fields` 刷新管线已接线（P0-4） | 中 |
| 18 | 注释性对象/比例列表 | ✅ | 无 |
| 19 | 外部参照附着/绑定/裁剪/按需加载 | 🟢 `--resolve-xref` 绑定几何+XCLIP v1（P0-1）；按需加载仍缺 | **高** |
| 20 | 图层状态/图层过滤器 | ✅ 状态；⚠️ 过滤器部分 | 低 |
| 21 | 打印样式 CTB/STB/页面设置 | ✅ 解析读写 | 无 |
| 22 | 布局/视口/视口冻结/裁剪 | ✅ | 无 |
| 23 | 材质/视觉样式/渲染设置 | ✅ 数据+渲染配方；❌ 光线追踪渲染 | 低 |
| 24 | 地理配准（GeoData/GEOGRAPHICLOCATION） | ✅ 对象；❌ 标记实体 | 低 |
| 25 | ACIS 3D 实体数据（SAT/SAB） | ✅ 解析/写出/历史 | 无 |
| 26 | 3D 建模运算（布尔/拉伸/扫掠/圆角…） | ❌ 无内核 | **高（战略）** |
| 27 | NURBS 曲面建模运算 | 🟡 数据级 | 中 |
| 28 | 网格建模（MESH 细分/编辑） | ⚠️ 数据级 | 中 |
| 29 | 活剖面/详图/模型文档视图 | 🟡 SECTIONLINE/ViewBorder；❌ 活剖面 | 中 |
| 30 | AEC 建筑对象 | ✅ 类型化编辑（子集）+透传 | 低 |
| 31 | Civil 3D 对象 | ✅ 几何解读+构建（子集）；❌ 动态更新链 | 中 |
| 32 | Map 3D 对象 | 🟡 目录化透传 | 低 |
| 33 | 未知对象/代理图形 | ✅ 无损透传+proxy 渲染 | 无（优势） |
| 34 | AUDIT/RECOVER | ✅ 结构化审计+保守修复+failsafe | 无 |
| 35 | 图纸集（DST）/VBA 工程 | ✅ 数据级 | 低 |
| 36 | 部分打开/大图形内存映射 | ⚠️ memmap2+尺寸上限+分片 | 低 |
| 37 | 光栅图像/OLE/Wipeout | ✅ | 无 |
| 38 | PDF/DWF/DGN underlay 内容 | ⚠️ 引用+宿主资源渲染；❌ PDF 光栅化 | 中 |
| 39 | 表格（ACAD_TABLE）/数据链接 | ✅ 表格；❌ Excel 数据链接 | 低 |
| 40 | 动作录制器/脚本/LISP 运行时 | ❌（非格式能力，属应用层） | 不适用 |

---

## 10. 真实图纸兼容性风险评估（场景化）

### 10.1 场景矩阵

| 图纸场景 | 打开/保存 | 几何完整性 | 语义完整性 | 风险 |
|---|---|---|---|---|
| 机械 2D（层/块/标注/公差） | ✅ | ✅ | ✅ | 低 |
| 建筑 AEC（墙门窗/多视图块） | ✅ | ✅（缓存图形） | 🟡 参数编辑子集 | 低-中 |
| Civil 3D（路线/曲面/走廊） | ✅ | ✅（解读几何） | 🟡 无更新链 | 中 |
| 测绘地形（等高线/高程点/编码） | ✅ | ✅ | ✅ | 低（fork GeoJSON/MVT 已验证） |
| **总装图（多 xref）** | ✅ | 🟢 `--resolve-xref` 已绑定几何（P0-1 v1） | 🟡 overlay 嵌套/前后裁剪面未处理 | **中** |
| **动态块大量使用（门窗表/标准件）** | ✅ | 🟢 v5 可求值（`--eval-dynamic`，含动作选择集、Array、Lookup 与 PolarStretch 距离驱动） | 🟡 PolarStretch 旋转分量仍缺（§10.3 第 5 条） | **中** |
| **参数化约束图（机构简图）** | ✅ | 🟡 保存态 | ❌ 无求解 | **高** |
| 扫描改造（点云底图） | ✅ 透传 | ❌ 点云不可用 | ❌ | 高 |
| 加密/签名图纸 | ✅ 解密读 | ✅ | ❌ 签名不验证/不能加密保存 | 中 |
| 含 PDF 底图 | ✅ | 🟡 需宿主供文件 | ⚠️ | 中 |
| 未知第三方插件对象 | ✅ 无损透传 | ✅（proxy 图形） | 🟡 | 低（设计优势） |

### 10.2 "保存不坏"与"打开会动"的本质区别
acadrust 的透传设计保证了**数据保真下限**（同版本往返无损，ACAD 2027 AUDIT 零错误有 harness 记录）；但 AutoCAD 打开图纸时的**行为保真**（动态块重算、约束维持、字段刷新、xref 加载）完全缺位。对"只读数据化"（GIS 导出）影响可控；对"编辑后再保存回 AutoCAD 继续工作"的场景，需明确告知用户语义边界。

### 10.3 fork 自身已知缺陷（本次审核确认，非 upstream 问题）
1. ~~**explode 快速路径语义不一致**~~（`insert.rs`）：✅ **已修复（P0-3 完成）**。translation-only INSERT 的 `explode_translate_fast` 原先将 Circle→Ellipse 且跳过 AttributeDefinition；现已统一为与常规路径等价的 clone + OCS-aware translate + resolve_properties（Circle/Arc 保留类型、attdef 恢复为变换后的定义）。原 4 个失败单元测试全部转绿（explode 过滤 112 项全通过），GIS 导出几何类型不再随插入点是否为零漂移。
2. GeoJSON 导出对 HATCH 图案填充仅导出 patternLines 属性（前端 Canvas 纹理方案），非矢量图案线——属设计选择，需文档化。
3. 本机 Esafenet 透明加密导致 `--all-features` 编译期 include_str! 失败（THIRD_PARTY_NOTICES.md / stroke_advances.md）——环境问题，CI 不受影响，但本地全功能验证需绕行（默认 features 验证）。
4. **HEAD 既有测试失败基线**（P0-1 期间经 `git stash` 复现确认，与本次改动无关）：`xref_linetype_localization` 2 项失败（线型本地化后数值漂移，-0.25 → 1.38e-309，疑似线型数据读写缺陷）；`entities::mtext_format::parser::tests::test_parse_color_reset` 1 项失败。两者留待独立修复。
5. **P0-2 动态块求值的语义边界**（v5 已收窄，非缺陷但需文档化）：
   - ~~**动作选择集缺失**~~：✅ **已补解码（v2）**。取证修正：选择集并非独立字段，而是 `BlockAction.dependencies` 中**与定义实体重合的句柄**（AutoCAD 把受影响实体与夹点/参数对象混存于 dependencies；4 个真实 fixture point/xy/polar/lookup.dwg 全部验证，如 point.dwg 的 Move 只选两条 Line 不选 Circle）。reader/writer 本就完整往返 dependencies（DWG 位流 + DXF 330），无需改 codec；求值器新增 `action_selection`（deps ∩ 定义实体）与 `for_each_selected`，仅变换选中实体；选择集被可见性隐藏时**不扩大为整块**。另发现真实文件的驱动参数经求值图边连接（参数→夹点→动作）而非列于 dependencies，新增 `driving_handles` 沿边反向遍历解析。无实体选择集记录时回退整块作用并计 `whole_block_actions`。
   - ~~**Array 动作未实现**~~：✅ **已落地（v3）**。取证（xy.dwg 实证）：`BlockArrayAction` 仅存 `column_offset`/`row_offset` 与 connections/deps，**计数不由文件存储**，而由驱动参数求值时导出——烘焙表示 *U4 为 4 列（x=0,25,50,75）×5 行（间距 20），对应保存态 X=100.59/Y=104.30，计数=`floor(|Δ|/offset)`。求值器新增 `array_cells`：XY 参数驱动 2D 网格（列沿 X、行沿 Y），Linear/Polar 驱动沿方向的单行；网格原点=参数 base 点，按 Δ 符号布局，副本经 `anchor` 落位（复用 MINSERT 网格模式），选择集经 v2 `action_selection` 机制。真实 xy.dwg 的**计数/列位置/行间距精确吻合**；AutoCAD 另在行轴内缩半个实体 extent（常量相位 -5），v3 不复现该相位（已记录边界）。零间距/无驱动/超百万单元显式记入 `unsupported`。
   - ~~**Lookup 查表动作未实现**~~：✅ **已落地（v4）**。取证（lookup.dwg / BLOCKLOOKUPPARAMETER 同块 My_Look_Block 实证）：`BlockLookupAction` 存 row_count×column_count 行优先字符串网格 `expressions` + 每列元数据 `columns{node_id, lookup_property, connection_name, unmatched_name}`；codec 本就完整往返（`dynamic_action_codecs.rs` 已断言），无需改。关键：`column.node_id` 与 `LookupParameter.index` 用的是参数 `element.eval.node_id` 空间（**非**图节点 id），标签列 = `column.node_id == lookup 参数自身 node_id`。求值器新增 `ParamState.node_id` + `node_by_id` 映射 + `ParamKind::Lookup`，**Lookup 预 pass** 先于几何动作：按当前标签（override > 保存态 cache_text > 回退）匹配行，把该行数值列经 node_id→参数句柄写入被驱动参数（`connection_name` 后缀判 X/Y/Angle/Distance 轴），再让 Stretch/Move 读到传播值。真实 lookup.dwg 的 Size 5/6/8 选择→十字中心精确吻合（center = Point + (distance−5, 0)）；custom/unmatched 标签保持保存态参数（不传播，仍 executed/faithful，与 AutoCAD 一致）。坏表维度/无匹配数值输出显式记入 `unsupported`。
   - ~~**PolarStretch 动作未实现**~~：✅ **已落地距离驱动子集（v5）**。取证（polar.dwg 实证 + 数值实验）：`BlockPolarStretchAction` 存 `points`（拉伸帧）、`bindings`（带顶点 indexes 的拉伸集）、`handles`（刚性移动集）、`distance_multiplier`/`angle_offset`，codec 本就完整往返（`dynamic_action_codecs.rs` 已断言 bindings/multiplier）。求值器新增 `ActionKind::PolarStretch`：位移=极矢量差 `polar(cur)−polar(def)`（复用 `translation_delta` 的 Polar 臂）×multiplier、经 angle_offset 旋转；bindings 顶点经 `stretch_entity` 拉伸、handles 锚点在帧内则刚性移动。**保守边界**：AutoCAD 的 PolarStretch 还随角度变化绕参数基点旋转选择集（数值实验证实简单旋转/缩放模型均不吻合烘焙几何，含 UpdatedBase/UpdatedEnd 链式与 offset 分量），该旋转分量未建模——**角度改变态显式 unsupported 回退保存态，绝不静默错画**；角度不变的距离驱动态精确求值。真实 polar.dwg 默认态 INSERT（h254/*U6，保存态=定义默认）两动作 executed、faithful、几何精确吻合烘焙表示；角度改变态 INSERT（h299/*U5）Polar Stretch unsupported。
   - **Stretch codes 未解释**：`BlockStretchAction.codes`（ stretch 方向/帧类型标志）未参与计算；无 `indexes` 时按帧多边形逐顶点测试（2 点=矩形，3+ 点=多边形）。
   - **chain_actions 标志未生效**：链式行为仅由 `BlockAction.dependencies` 的拓扑序决定。
   - **PolarStretch 旋转分量（角度改变态）与约束类参数**显式记入 `report.unsupported`，几何保持不变；`is_faithful()` 为假时 EXPLODE **回退保存态几何**，绝不静默替换。
   - 求值默认关闭（`dynamic_block_evaluation = false`），既有导出路径逐字节不变（已用 R12 fixture 冒烟验证）。

---

## 11. 差距清单与优先级

### P0（直接影响图纸数据化成果正确性，建议 0–3 个月）
| 编号 | 差距 | 验收标准 |
|---|---|---|
| P0-1 ✅ | ~~xref 几何解析/绑定 API~~ **已完成（v1）** | `CadDocument::resolve_xrefs(doc, resolver)`：按 BlockRecord.xref_path 经宿主 `XrefResolver`（库无 IO）递归加载、循环/深度/unloaded/unresolved 报告、bind（`XREF$0$`）与 insert 双命名模式、XCLIP 裁剪应用到导出 —— 已达成（`tests/xref_resolve.rs` 24 项全绿，含 DWG 往返；dxf2json `--resolve-xref` 集成） |
| P0-2 ✅ | ~~动态块求值引擎（核心动作子集）~~ **已完成（v5，含动作选择集、Array、Lookup 与 PolarStretch 距离驱动子集）** | `CadDocument::evaluate_dynamic_block(insert, params)`：Visibility + Stretch/Move/Rotate/Scale/Flip/Array/Lookup/PolarStretch（距离驱动）可求值；改参数→重算 INSERT 几何；链式动作拓扑序 + 防循环；不求值动作显式报告并回退保存态。**v2 补**：Move/Rotate/Scale/Flip 按动作选择集（dependencies ∩ 定义实体）作用，驱动参数经求值图边反向遍历解析。**v3 补**：Array 复用 MINSERT 网格按驱动参数（XY/Linear/Polar）展开选择集，计数=floor(距离/间距)，真实 xy.dwg 计数/列位置/行间距精确吻合。**v4 补**：Lookup 查表按标签匹配行、经 eval.node_id 映射把数值列传播到被驱动参数（预 pass 先于几何动作），真实 lookup.dwg Size 5/6/8 选择→十字中心精确吻合。**v5 补**：PolarStretch 距离驱动子集（bindings 顶点拉伸 + handles 刚性移动，位移=极矢量差×multiplier），角度改变态（旋转分量未建模）显式 Unsupported 回退保存态，真实 polar.dwg 默认态精确吻合烘焙表示（`tests/dynamic_block_eval.rs` 42 项全绿，含真实 point.dwg/xy.dwg/lookup.dwg/polar.dwg 验证与 DXF 往返；dxf2json `--eval-dynamic` 集成）。**未达成部分**：PolarStretch 旋转分量（角度改变态）未实现（显式 Unsupported）；Array 行轴常量相位内缩未复现；Stretch codes/chain_actions 未解释；AutoCAD 实图全参数扫描 < 1e-6 对比尚未做（见 §10.3 第 5 条） |
| P0-3 ✅ | ~~fork explode 快速路径修复~~ **已完成** | 快速路径与常规路径语义一致（Circle uniform 保留、attdef 保留）；4 个失败测试转绿；GIS 导出几何类型稳定 —— 已达成（`cargo test --lib explode` 112 全绿） |
| P0-4 ✅ | ~~字段 AcObjProp 常用属性求值~~ **已完成（v1）** | 取证发现求值引擎已完备（面积/长度/半径/块属性/自定义属性均可求值），真正缺口是刷新管线未接线 —— 已补 `CadDocument::refresh_fields(ctx)` + `dxf2json --eval-fields`，标题栏字段不再冻结（`tests/field_refresh.rs` 10 项全绿，含 CLI 冒烟）。v1 边界：只写宿主文本，FIELD 对象缓存值保持存储态 |

### P1（完整性与专业场景，3–9 个月）
| 编号 | 差距 | 验收标准 |
|---|---|---|
| P1-1 | 2D 约束求解器 | 增量式求解（图分解+Newton），支持 §5.2(b) 全部已解码约束类；拖动受约束几何后自动维持；与 AutoCAD 解对比 |
| P1-2 | POINTCLOUD 实体类型化 | 读写 AcDbPointCloud（含 .rcp 引用/裁剪/LOD 元数据）；点云→GIS 导出可选抽稀 |
| P1-3 | CENTERMARK / SECTIONOBJECT / GEOPOSITIONMARKER | 类型化读写+渲染；活剖面至少输出剖切几何 |
| P1-4 | PDF underlay 光栅化 | 内置或可选 PDF 渲染（pdfium 绑定/纯 Rust 子集），不再依赖宿主供文件 |
| P1-5 | 写侧密码加密 + 签名验证 | 加密保存可被 AutoCAD 打开；签名验证报告（不要求签名生成） |
| P1-6 | 字段 AcExpr / 表格数据链接 | 表格求和/公式字段刷新；Excel 数据链接只读导入 |
| P1-7 | 关联阵列/关联标注重算 | AssocArray/AssocDim 动作体执行，修改源后从动更新 |

### P2（战略级，9–18 个月，需立项决策）
| 编号 | 差距 | 路线选项 |
|---|---|---|
| P2-1 | 3D 建模内核 | A. 自研 B-rep 布尔（难度极高）；B. 绑定 truck（纯 Rust B-rep，MPL 兼容需核实）；C. OCCT C++ 绑定（LGPL 例外条款）；D. 与 ShapeManager 授权方合作。**建议 B 优先评估** |
| P2-2 | NURBS 曲面建模运算 | 依赖 P2-1 内核；先做数据级→面片化增强 |
| P2-3 | Civil 3D 动态更新链 | 走廊/路线/曲面依赖图重算；领域算法已有基础（civil/create），补依赖传播 |
| P2-4 | 协调模型/点云渲染管线 | NWD 解析（专有格式，风险高）；点云 LOD 渲染 |
| P2-5 | Map 3D 对象解读 | 从目录化→类型化（需求驱动） |

---

## 12. 后续实现路线（建议）

### 阶段一：语义执行层地基（0–3 个月，~6–8 人月）
1. ~~**P0-3 fork explode 修复**~~：✅ **已完成**。统一快速/常规路径语义（clone + translate + resolve_properties），4 个失败测试转绿，explode 全套 112 项与 6 个集成测试目标 23 项通过。
2. ~~**P0-1 xref 解析**~~：✅ **已完成（v1）**。
   - 新增 `src/document/xref.rs`（~1740 行）：`XrefResolver` trait（宿主提供路径映射/文档，保持库无 IO 依赖）；`XrefResolveOptions{mode, max_depth=32, clip}` + `XrefResolveReport`（resolved/skipped 明细）
   - 递归加载 + 路径缓存 + 循环检测 + 深度限制；bind（`XREF$0$SYM`，冲突递增 `$N$`）与 insert（plain，复用宿主既有定义）两模式；两阶段符号合并（Layer/LineType/TextStyle/DimStyle/AppId）+ 父占位符 `XREF|SYM` 保留 handle 重命名；块递归合并（匿名块 `*X{n}`）；ATTRIB 双存储（DWG 内联 + DXF 平铺）；XDATA 应用名重映射
   - XCLIP：INSERT.xdictionary→ACAD_FILTER→SPATIAL 链路，块定义空间裁剪生成匿名副本（Line/LwPolyline/Polyline2D/3D 精确裁剪，Circle/Arc 离散化 fallback 计数，不支持类型保留计数），INSERT 身份与滤镜保留
   - 集成：`dxf2json --resolve-xref`（按输入目录解析相对路径，DXF/DWG 分派）
   - 验证：`tests/xref_resolve.rs` 24 项全绿（命名/占位符/嵌套/循环/深度/变换/块/ATTRIB/DWG 往返/XCLIP 矩形与多边形；审核后新增 MINSERT 裁剪保留计数、占位图层线型引用、跨目录嵌套 CLI 3 项）；全 lib 2190 过 + 1 既有失败（见 §10.3 第 4 条）；ACAD/BricsCAD harness 实图对比留待后续
   - v1 边界：overlay 嵌套语义、XCLIP 前后裁剪面未处理（模块文档已注明）
3. ~~**P0-2 动态块求值**~~：✅ **已完成（v5 核心子集，含动作选择集、Array、Lookup 查表与 PolarStretch 距离驱动子集）**。
   - 取证修正：请求中提到的 `render/dynamic_block.rs` **并不存在**；`render/compile.rs:1119` 对 `ExtendedEntityData::DynamicBlock(_)` 直接跳过，渲染期无任何求值。因此求值器落在 document 层，复用 `dynamic_properties.rs` 已有的图/缓存读取基础设施。
   - 新增 `src/document/dynamic_block.rs`（~1495 行）：`evaluate_dynamic_block(insert, params) -> Result<DynamicBlockEvaluation>`，返回 `{definition, base_point, entities, report}`；`DynamicEvalReport{visibility_state, executed, unsupported, cyclic, whole_block_actions}` + `is_faithful()`
   - 参数态三级优先级：**定义默认值 ← INSERT 保存态缓存 ← 调用者覆盖**（按显示名精确/大小写不敏感匹配）；保存态走 INSERT.xdictionary→`AcDbBlockRepresentation`→`AppDataCache`→`ACAD_ENHANCEDBLOCKDATA`→`<node_id>`→XRecord
   - 动作图：BR 扩展字典→`ACAD_ENHANCEDBLOCK`→`EvaluationGraph`；**Kahn 拓扑排序**按 `BlockAction.dependencies` 定序，环内动作跳过并记入 `report.cyclic`（防循环）
   - 动作语义：Visibility 按 `all_blocks`/`visible_blocks` 精确过滤成员（未知状态名不过滤）；Stretch 顶点级（Line/LwPolyline/Polyline3D/Polyline2D，有 `indexes` 则只动列出的点，否则按帧多边形逐顶点测试），其余实体锚点在帧内则刚性移动；Move/Rotate/Scale/Flip 用 `Transform` 原语（镜像走 `apply_mirror_with_options`，正确处理 Arc/Text/Hatch），**v2 按动作选择集作用**（`action_selection` = dependencies ∩ 定义实体，`for_each_selected` 只变换选中实体；选择集被可见性隐藏时不扩大为整块；无记录时回退整块并计 `whole_block_actions`）；驱动参数经 `driving_handles` 沿求值图边反向遍历解析（真实文件的参数→夹点→动作链路）；`distance_multiplier` 为 0 视为 1，`angle_offset` 参与旋转；**v3 Array** 经 `array_cells` 复用 MINSERT 网格：XY 驱动 2D 网格（列沿 X/行沿 Y）、Linear/Polar 驱动沿方向单行，计数=`floor(|Δ|/offset)`（夹至少 1），原点=参数 base 点、按 Δ 符号布局，副本经 `anchor` 落位并只展开选择集；零间距/无驱动/超百万单元记入 `unsupported`；**v4 Lookup** 按标签匹配行、经 `eval.node_id`→参数句柄映射把数值列写入被驱动参数（Linear/Rotation/Point/XY/Polar，`connection_name` 后缀判轴），预 pass 先于几何动作保证 Stretch/Move 读到传播值；custom/unmatched 标签保持保存态；**v5 PolarStretch** 距离驱动子集：位移=极矢量差×multiplier（angle_offset 旋转），bindings 顶点经 stretch_entity 拉伸 + handles 锚点帧内刚性移动；角度改变态（旋转分量未建模）显式 unsupported 回退保存态
   - 集成：`explode_from_document_inner` 在 MINSERT 守卫后解析动态定义（`is_dynamic_block` 过滤），**仅当 `report.is_faithful()` 时替换几何**，否则回退原 `br.entity_handles` 路径；缓存 key 追加 definition handle（第 11 段）与 INSERT handle（第 12 段，仅求值开启时）防止不同保存态 INSERT 共享缓存；`dxf2json --eval-dynamic` 开关（`doc.dynamic_block_evaluation`，默认 false）
   - 验证：`tests/dynamic_block_eval.rs` **42 项全绿**（程序化 fixture：可见性默认/覆盖/保存缓存、Point 与 Linear 驱动的 Move、Rotate/Scale 绕基点、Flip 镜像、Stretch 帧内顶点与记录 indexes、链式依赖序、循环跳过、Unsupported 报告、非动态块报错、EXPLODE 集成与回退；**v2 新增 7 项**：Move/Rotate/Scale/Flip 选择集作用域、选择集被可见性隐藏不扩大、真实 point.dwg 的 Move 只动两条 Line 不动 Circle、同验证经 DXF 往返后仍成立；**v3 新增 5 项**：XY 阵列网格展开与选择集作用域、Linear 沿方向单行阵列、零间距显式 Unsupported、真实 xy.dwg 阵列计数/列位置/行间距精确吻合、同验证经 DXF 往返后仍成立；**v4 新增 6 项**：Lookup 选择列表驱动 Linear→Move 精确平移、选择列表驱动 Rotation→Rotate 精确旋转角、坏表维度/非数值输出显式 Unsupported、真实 lookup.dwg 选中行传播（Size 5/6/8 十字中心精确吻合）与保存态 custom 保持、同验证经 DXF 往返后仍成立；**v5 新增 5 项**：PolarStretch 距离驱动 binding 顶点与 handles 刚性移动精确平移、角度改变态显式 Unsupported 几何不变、distance_multiplier 缩放位移、真实 polar.dwg 默认态 faithful（几何吻合烘焙 *U6）与角度改变态 unsupported、同验证经 DXF 往返后仍成立；**审核后新增 4 项**：约束参数/用户参数/未知与 proxy 动作节点显式 Unsupported、同块同变换不同保存态的 explode 缓存分离）；全 lib **2190 过 + 1 既有失败**（与基线一致）；`xref_resolve` 24 项、dynamic_properties 9 项、dynamic_action_codecs 2 项、dynamic_block_purge_preventer 4 项、dynamic_block_rotate_action_class 3 项、explode_block_modeler_members 9 项、explode_document_roundtrip 1 项、hatch_explode 4 项、explode_region_acis_edges 5 项、field_refresh 10 项均全绿；`xref_linetype_localization` 2 项仍为既有失败基线。dxf2json 冒烟：R12 fixture 开关前后输出逐字节一致
   - **剩余边界**：PolarStretch 旋转分量（角度改变态）未实现（显式 Unsupported）；Array 行轴常量相位内缩（半个实体 extent）未复现；Stretch `codes` 与 `chain_actions` 标志未解释；AutoCAD/BricsCAD 实图全参数扫描对比留待后续。详见 §10.3 第 5 条
   - 后续（v6）：PolarStretch 旋转分量；Array 行相位内缩精化；建立 AutoCAD 参数扫描 fixture 库做 < 1e-6 对比
4. ~~**P0-4 AcObjProp 字段**~~：✅ **已完成（v1，阶段一收尾）**。
   - 取证修正：`fields.rs` 的 AcObjProp/AcExpr/AcVar CustomDP 求值引擎**已完备**（原报告 §5.2(c) 描述过时，已修正）；`fields::resolve` 无任何生产路径调用才是真缺口
   - 新增 `CadDocument::refresh_fields(ctx) -> FieldRefreshReport{refreshed, kept}`：按 handle 序遍历 `_text` 容器的宿主（MTEXT/TEXT/ATTDEF/INSERT 内联 ATTRIB，复用 `text_host` 可变入口），求值成功写回缓存文本，失败保留保存态（与 `resolve` 同一契约）；同步修正 fields.rs 模块文档的过时声明
   - 集成：`dxf2json --eval-fields`（opt-in，位于 xref 解析之后、explode 之前）；`CliFieldContext` 仅提供壁钟（日期类字段），登录名/环境变量等保持引擎"不知道"默认值
   - 验证：`tests/field_refresh.rs` **10 项全绿**（面积刷新/DXF 往返后刷新/长度与半径/INSERT 内联属性/TEXT 与 ATTDEF 宿主/自定义属性 CustomDP/缺失对象保留缓存/模板前后缀保留/无字段 noop/CLI `--eval-fields` 冒烟对比导出 text）；既有 field 目标 29 项全绿（count_regressions 8/custom_dp 9/formula_nested 6/formula_operands 3/spline_properties 3）；全 lib 2190 过 + 1 既有失败（基线一致）；dynamic_block_eval 15/xref_resolve 21 无交叉影响
   - v1 边界：只写回宿主文本，FIELD 对象自身缓存值保持存储态（AutoCAD 按 FIELDEVAL 自行重算）；表格单元格字段走 `resolve_handle` 单独入口，不在批量刷新内；未求值字段绝不静默置空
5. **审核后加固（5 项 Major 修复，代码审核子代理 + 人工复核）**：① 约束/用户参数与未知/proxy 动作节点显式记入 `unsupported`（消除静默 faithful，`ActionKind::Unsupported` 不再 dead-code）；② XCLIP 副本对 MINSERT/不可炸开块保留原实体并计 `clip_retained`（不再静默丢几何）；③ bind 重命名后占位图层的线型引用经 `parent_lookup` 回退重映射（不再悬空）；④ explode 缓存键追加 INSERT handle（同块同变换不同保存态不再串用缓存）；⑤ dxf2json 嵌套 xref 相对路径按 `parent.source_path` 目录锚定（跨目录嵌套参照可加载）。新增 7 项回归测试（dynamic_block_eval 38→42、xref_resolve 21→24），全量回归与基线一致。

### 阶段二：专业完整性（3–9 个月，~10–12 人月）
- P1-1 约束求解器（4 人月）：建议采用"约束图分解 + 牛顿迭代"经典架构（参考 SolveSpace 思路，注意 GPL 隔离，clean-room 实现）；先支持线/圆/弧/点，再样条
- P1-2 POINTCLOUD（1.5 人月）：ODA spec 有公开记录；.rcp/.rcs 为专有格式，先做引用+边界+抽稀点导出
- P1-3 三实体（1.5 人月）：CENTERMARK 最简单（关联圆心标记），SECTIONOBJECT 次之（剖切面+边界），GEOPOSITIONMARKER 复用 GeoData
- P1-4 PDF underlay（1.5 人月）：可选 feature 绑定 pdfium（BSD）或纯 Rust 子集；保持默认无重依赖
- P1-5 加密写出（0.5 人月）：security.rs 的 RC4/derive_key 已对称，补 writer 集成+AcDb:Security 段写出
- P1-6/P1-7（2 人月）

### 阶段三：3D 内核战略（9–18 个月，需独立立项）
- 先做 **truck 可行性评估**（1 人月 spike）：布尔/拉伸/扫掠 API 对 ACIS B-rep 的往返转换（SAT→truck→SAT），验证拓扑保真与许可证兼容
- 若可行：以 feature `modeling` 引入，ACIS 数据层与内核解耦（现有 acis/types.rs 即中间表示）
- 若不可行：退回"数据级 3D + 面片化增强"，明确产品边界（GIS/数据化场景本就不需要建模内核）
- Civil 3D 更新链（P2-3）可与阶段二并行，领域算法基础已在 civil/create

### 横向持续项
- **语料库扩张**：当前验证依赖 fixture + 私有语料（Ottosson ~2000 张不可独立复跑）；建议建立公开回归语料（含动态块/约束/xref/点云各 50+ 张），纳入 CI
- **双 CAD 验证 harness 常态化**：ac1009 的 ACAD Core Console + BricsCAD 脚本模式推广到所有新能力
- **性能**：fork 的 Arc 缓存展开已见效；xref/动态块求值需沿用 cache 模式避免 O(n²)
- **文档**：每项"数据级 vs 执行级"边界写入 API 文档（现有 dynamic_properties.rs 的诚实注释是好范式）

---

## 13. 附录

### 13.1 关键证据文件索引
| 结论 | 文件 |
|---|---|
| 版本矩阵 | src/io/dwg/dwg_version.rs:46-52 |
| 48 实体变体 | src/entities/mod.rs（EntityType 枚举） |
| 37 对象变体 | src/objects/mod.rs（ObjectType 枚举） |
| 动态块只读投影（不求值） | src/document/dynamic_properties.rs:1-2 |
| 动态块求值 v5（P0-2，含动作选择集、Array、Lookup 与 PolarStretch 距离驱动） | src/document/dynamic_block.rs；tests/dynamic_block_eval.rs |
| 渲染期跳过动态块 EED | src/render/compile.rs:1119 |
| 约束类清单 | src/io/dwg/dwg_stream_readers/object_reader/associative.rs:1300-1400 |
| 字段引擎与刷新管线（P0-4） | src/fields.rs（resolve/refresh_fields）；tests/field_refresh.rs |
| 密码解密 | src/io/dwg/security.rs |
| 无损透传 | src/entities/unknown_entity.rs:1-12 |
| ACIS 基本体 | src/entities/acis/primitives.rs（8 个 build_*） |
| xref 拒绝展开 | src/entities/insert.rs（explode_from_document_inner 的 xref 检查） |
| R12 限制 | src/docs/ac1009_support.md "Remaining Limits" |
| fork explode 缺陷 | src/entities/insert.rs:438-475 + 4 个失败测试（HEAD 复现） |
| 渲染/underlay | src/render/compile.rs:1211,3420 |
| Civil/AEC 深度 | src/classes/civil/mod.rs、src/classes/arch/mod.rs、CHANGELOG 0.6.9 |

### 13.2 与 AutoCAD 对比的基准说明
- AutoCAD 2018–2027 文件格式均为 AC1032，故"最新 DWG 读写"差距为零（容器层）
- AutoCAD 行为层基准：动态块求值（BEDIT/BLOCKEDIT）、参数化（CONSTRAINTBAR/GEOMCONSTRAINT）、字段（FIELD）、xref（XATTACH/XBIND）、点云（POINTCLOUDATTACH）、活剖面（SECTIONPLANE）
- 3D 内核基准：ShapeManager（ACIS 授权），开源替代评估见 §12 阶段三

### 13.3 术语
- **数据级/保存态**：对象字节与字段被完整解析、可无损写回，但不执行其语义
- **执行级/行为态**：能按 AutoCAD 规则重算对象（求值/求解/绑定/更新）
- **透传（passthrough）**：未知记录原样保存，保证同版本往返不丢数据

---

*报告完。所有"缺失"结论均经全库 grep 零命中验证；所有"已有"结论均定位到实现文件。建议将 §11 优先级表纳入迭代计划，P0 四项直接决定 GIS 数据化成果的正确性上限。*