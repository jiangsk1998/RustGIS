---
name: road-extraction
description: 从遥感影像自动提取道路矢量图层：预处理（去噪/增强/裁剪）→ 像素分类语义分割（置信度阈值）→ 道路中心线矢量化和后处理（断线桥接/毛刺去除/节点简化）→ OGC 标准矢量图层并自动附加道路长度与置信度字段。用于"道路提取""路网矢量化""影像转道路线""提取道路中心线"。
---

# 遥感影像道路矢量提取

用 RustGIS 内置像素分类器（MLP 深度学习工具）+ GeoLibre 矢量化工具，把单/多波段遥感影像
变成可直接编辑的 OGC 简单要素道路线图层。整条链路**全程用命令和工具编排，不写脚本**。

## 定位与适用

- **输入**：带空间参考（EPSG）的可见光/多光谱影像，0.1–5 m 地面分辨率最佳
  （高分航空/无人机/高分卫星）。全色或三波段 RGB 可用但精度偏低，多光谱更好。
- **产线**：二值道路栅格 → 骨架中心线。**不适合**雷达影像、侧视斜片、树木/建筑重遮挡场景，
  这类请先说明再尝试。
- **分类器不是预训练模型**：RustGIS 的 `dl.classify` 是像素级 MLP，要么使用工程里已训练的
  同名模型（model 参数），要么给一组"道路/非道路"训练样本面（training + classField）。
  没有现成道路模型时，**必须先采集训练样本**，否则无法分割。

## 输入参数规范

| 参数 | 必填 | 说明 |
|---|---|---|
| image | 是 | 输入栅格图层名（任意 RustGIS 支持的影像格式，可单/多波段） |
| training | 二者其一 | 道路/非道路训练面图层；或改用 model |
| classField | 配 training | 训练面里标识类别的字段（如 class：1=道路，0=非道路） |
| roadClass | 配 training | classField 中代表**道路**的取值（默认 1） |
| model | 二者其一 | 工程内已训练的道路模型名（替代 training/classField） |
| threshold | 否 | 置信度阈值 0–1，**默认 0.7**；越高越保守、漏提增多 |
| outputCrs | 否 | 输出矢量 EPSG；**默认继承输入影像的空间参考** |
| aoi | 否 | 裁剪范围多边形图层（限定处理区，降低算力） |
| bands | 否 | 分类所用波段（1 基，默认全部有效波段） |

## 步骤 0：前置校验（每次必做，失败即停并说明）

1. `run_command` → `raster.info`，`{"layer": <image>}`。核对：
   - 返回的 georeferenced 必须为 true。**为 false 立刻停止**，回报："影像缺少空间参考（未定义坐标系），
     请先用 Georeference 或 `raster.project` 赋予坐标系后再提取。"
   - 记下 crs（标签，含 EPSG）、extent、cellSize（判断是否米制）、bands。
   - cellSize 为度（经纬度）时，后面 gap_distance 与 simplify_tolerance 的距离单位是度，
     不能直接用米，需按约 1e-5 度/米量级折算，或先投影到米制再处理。
2. `list_layers` 确认 training/model 存在；training 需含 classField 且道路类有效像素充足
   （每类至少覆盖 5 个以上像素，见 `dl.classify` 报错）。
3. 全程记录日志：每一步记下"命令/工具 + 关键参数 + 输出图层名 + 要素数"，最后汇总回用户；
   需要落盘留档时把关键中间层用 `share.exportLayer` 导出。

## 步骤 1：预处理

顺序：噪声过滤 → 对比度增强 →（可选）辐射校正 →（可选）裁剪。

1. **噪声过滤**（`run_tool`，GeoLibre）：`geolibre:median_filter`
   `{"input": <image>, "filter_size_x": 3, "filter_size_y": 3}`。
   - 窗口保持 3（奇数）：太大（≥7）会把细窄道路抹掉。把返回的图层名记为 clean。
2. **对比度增强**（可选，改善分类可分性）：`geolibre:percentage_contrast_stretch`
   `{"input": clean, "clip": 2.0}`。输出记为 stretch。
3. **辐射校正**（可选，仅当有雾霾/阴影/大气影响时）：`geolibre:dark_object_subtraction`
   `{"inputs": [<上一步输出>], "percentile": 1.0}`。
   - 注意 inputs 是**数组参数**：单幅影像传单元素数组；若工具报"数组参数绑定失败"，
     跳过此步，改用步骤 1.2 的对比度拉伸作为归一化，并在日志注明"辐射校正未执行"。
4. **裁剪到 AOI**（可选，有 aoi 时）：`run_command` → `raster.process`
   `{"layer": <上一步输出>, "operation": "clip", "polygon": <aoi>, "name": "road_pre"}`
   （无 AOI 用 `"extent": [minLon,minLat,maxLon,maxLat]`）。

把预处理最终结果图层名统一记为 prep（按实际返回名）。

## 步骤 2：道路语义分割（生成二值道路栅格）

1. **分类**：`run_command` → `dl.classify`
   - 用训练样本：`{"layer": <prep>, "training": <training>, "classField": <classField>, "bands": <bands 可选>, "name": "road_cls"}`
   - 或用已训练模型：`{"layer": <prep>, "model": <model>, "name": "road_cls"}`
   - 输出为**双波段**：波段 1 = 类别值（1..N），波段 2 = 该像素的类别置信度（0–1）。
   - 返回里 classes: [{value, class, pixels}] 给出"波段值 ↔ 类别字段值"的对应。
2. **确定道路类索引** ri：在返回的 classes 中找到 class == roadClass 的 value 即为 ri。
   二分类时 ri 为 1 或 2。**务必用返回的对应关系，不要臆测顺序。**
3. `raster.info` 核对 road_cls 确有 2 个波段；不足 2 即报错停止。
4. **构造"道路指示 × 置信度"栅格** road_conf：`run_command` → `raster.function`
   - ri == 1 时：`{"layer": "road_cls", "function": "bandMath", "expression": "(2-b1)*b2", "name": "road_conf"}`
   - ri == 2 时：`{"layer": "road_cls", "function": "bandMath", "expression": "(b1-1)*b2", "name": "road_conf"}`
   - 说明：b1 是类别波段、b2 是置信度波段。bandMath 只支持 `+ - * /`，不含比较运算符，
     故用类别值算术构造 0/1 指示再乘置信度——这样背景像素置信度再高也被置 0。
5. **置信度阈值二值化** road_bin：`run_command` → `raster.function`
   `{"layer": "road_conf", "function": "threshold", "band": 1, "value": <threshold>, "name": "road_bin"}`
   （threshold 把 ≥ 阈值的像元置 1，其余置 0）。
6. `raster.info` 核对 road_bin 波段极值落在 {0,1} 内。
7. **空结果检测**：若 road_bin 的 max <= 0（无任何道路像元）→ **停止并友好提示**：
   "未识别到道路。可尝试：① 降低置信度阈值（如 0.5）重跑步骤 2；② 检查训练样本是否覆盖该影像
   的光谱/光照条件并补充样本重训；③ 确认影像分辨率与道路可辨性。"

## 步骤 3：矢量化与后处理（二值栅格 → 干净中心线）

**首选一站式工具**（`run_tool`，GeoLibre）：`geolibre:extract_scanned_features`
`{"input": "road_bin", "feature_type": "lines", "foreground_value": 1, "noise_size": <去噪像元数>,
"gap_distance": <桥接距离>, "simplify_tolerance": <简化容差>, "band": 1}`

- 单工具即完成：骨架提取、线追踪、噪声去除、空洞填充、断线桥接、Douglas-Peucker 节点简化。
- 参数按像元尺度给（距离单位为栅格 CRS 单位，米制时即米）：
  - noise_size：去除的碎斑像元数，默认偏小；噪声多时 8–20，干净影像 4。
  - gap_distance：桥接近共线断点的距离，道路有小缺口时给 3–15（米）；0 为关闭。
  - simplify_tolerance：约 1 个像元大小（如 1 m 影像取 1）。
- 输出为**经纬度（WGS84）**道路线图层，记为 lines（取返回的图层名）。

**可选加强（仅当一站式结果仍不满意时按需追加，`run_tool`）**：
- 断点残留：`geolibre:snap_endnodes` `{"input": <lines>, "snap_tolerance": <米>}`。
- 短线毛刺：`geolibre:trim_line` `{"input": <lines>, "dangle_length": <米>, "keep_short": false}`。
- 节点仍密：`geolibre:simplify_features` `{"input": <lines>, "tolerance": <米>}`。
- 每次追加后都要 `list_layers` 核对要素数没有异常骤减。

## 步骤 4：属性与 OGC 输出

在 lines 上按顺序补字段：

1. **道路长度**（`run_tool`）：`calculateGeometry` `{"input": <lines>}` → 自动加 length_km
   （测地长度，公里）。
2. **每条道路平均置信度**：用微小缓冲 + 分区统计取均值，再回写（规避
   extract_raster_values_at_points 的 EPSG:0 已知问题）：
   - `run_command` → `edit.addField` `{"layer": <lines>, "name": "road_id", "type": "long"}`
   - `run_command` → `edit.calculateField` `{"layer": <lines>, "field": "road_id", "expression": "$id"}`
   - `run_tool` → `buffer` `{"input": <lines>, "distance": 1, "units": "Meters", "dissolve": "None"}`
     得到每条线一个缓冲面（buffer 会**继承原字段**，含 road_id），记为 buf。
   - `run_tool` → `zonalStats` `{"raster": "road_conf", "polygons": <buf>, "bands": "1", "stats": "Mean", "prefix": "conf_"}`
     → 输出面层保留 road_id 并新增 conf_mean（背景像元在 road_conf 中为 0，均值即道路平均置信度）。
   - `run_tool` → `joinField` `{"target": <lines>, "targetField": "road_id", "joinTable": <上一步输出>, "joinField": "road_id"}`
     → 线图层得到 conf_mean 字段。
   - 若其中任一步失败（如坐标系不匹配）：跳过置信度字段、**明确说明**并把 conf_mean 视为不可用，
     不静默丢弃；长度字段与后续输出照常。
3. **坐标系**：默认继承输入影像。
   - 目标 EPSG = outputCrs（若给出），否则取步骤 0 `raster.info` 的 crs 中 EPSG 代码。
   - 若目标不是 EPSG:4326：`run_tool` → `geolibre:reproject_vector`
     `{"input": <lines>, "epsg": <目标 EPSG>}` → 记为 road_final；否则 road_final = lines。
   - `raster.info` 无法解析出数值 EPSG 时，保持 WGS84 并**说明**输出坐标系未能继承。
4. **命名**：`run_command` → `layer.rename` `{"name": "道路提取成果"}`（或用户指定名）。
5. **OGC 导出**（按需）：`run_command` → `share.exportLayer`
   `{"layer": "道路提取成果", "path": "roads.geojson"}`。
   GeoJSON 即 OGC 简单要素；导出 .gpkg/.shp 时用 `"crs"` 指定坐标系。
   输出的每个线要素都是标准 OGC LineString/MultiLineString，属性含 length_km 与 conf_mean。

## 异常与日志

- **无空间参考**：步骤 0 georeferenced=false → 停止并提示赋予坐标系。
- **空识别结果**：步骤 2.7 max<=0 → 停止并给出"降阈值/补样本/查可辨性"三条建议。
- **类别索引不确定**：一律以 `dl.classify` 返回的 classes 映射为准；拿不到映射不继续二值化。
- **全流程日志**：每步记录命令/工具、关键参数、输出图层名、要素数；GeoLibre/原生命令的
  notices 会被 Session 报告，不得吞掉；需要留档时导出中间栅格/矢量。
- 中间图层（预处理栅格、road_cls/road_conf/road_bin、buf、zonal 输出）验收后用 `layer.remove`
  清理，只保留最终成果与必要源图层。

## 结果验证

1. `list_layers` 看成果层要素数 > 0；`read_features` 抽查 length_km>0、conf_mean 在 0–1 内。
2. 目视叠加：把成果层叠到原影像上（LineString 应贴合影像中的道路中心），导出对比图
   `share.exportMap`。
3. 拓扑粗检：线应连续、无明显断头毛刺；断头多 → 回步骤 3 调 gap_distance/snap_endnodes；
   毛刺多 → 调 trim_line 的 dangle_length。
4. 坐标系核对：成果层 CRS 等于 outputCrs 或输入影像 EPSG；length_km 之和与已知路网量级吻合。
5. 精度抽检：在影像上人工量测若干路段，与成果位置偏差应在一个像元级；不达标回步骤 2 调阈值或补样本。

## 经验与坑位

- **二分类**：训练样本只用"道路/非道路"两类，road_conf 的算术构造才成立；
  多类时需另设掩膜组合。
- **别用 bandMath 做比较**：它只有四则运算；置信度筛选必须走 `raster.function` 的 threshold。
- **别用 extract_raster_values_at_points**：已知输出 EPSG:0；用 buffer+zonalStats+joinField 代替。
- **噪声窗口宁小勿大**：中值滤波 >3 可能抹断细路。
- **GeoLibre 输出图层名取工具显示名**：如 `geolibre:median_filter` → "Median Filter"、
  `geolibre:extract_scanned_features` → "Extract Scanned Features"，**不是**传入的 output 参数值。
  下游一律用 `list_layers` 返回的真实图层名衔接，别硬编码期望名。
- **GeoLibre 输出是 WGS84**：要继承输入 CRS 必须显式 `geolibre:reproject_vector` 回投。
- **数组参数（inputs 等）可能绑定失败**：优先单输入工具，必要时按上文绕行并说明。
- **米制判断**：cellSize 为度时所有距离参数要折算，或先 `raster.project` 到米制再处理。

## 工具 ID 备忘

- 命令（`run_command`）：`raster.info` / `raster.process` / `raster.function` / `dl.classify` /
  `edit.addField` / `edit.calculateField` / `layer.rename` / `layer.remove` / `share.exportLayer`。
- 内置工具（`run_tool` 裸 id）：`buffer` / `zonalStats` / `joinField` / `calculateGeometry`。
- GeoLibre 工具（`run_tool`，`geolibre:` 前缀）：`geolibre:median_filter` /
  `geolibre:percentage_contrast_stretch` / `geolibre:dark_object_subtraction` /
  `geolibre:extract_scanned_features` / `geolibre:snap_endnodes` / `geolibre:trim_line` /
  `geolibre:simplify_features` / `geolibre:reproject_vector`。
