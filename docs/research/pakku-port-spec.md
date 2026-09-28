# pakku.js 弹幕合并 — 原样复刻规格（对照 `src/core/danmaku_merge.rs` 逐项对齐）

来源：`D:\Projects\pakku.js` @ `2cb6f52aba70d6b685aaff9a1c03aabec7f299b2`，`manifest.json:4` 版本 **2026.5.1**。
对照目标：`D:\Projects\bili-rs\src\core\danmaku_merge.rs` + `src/api/video.rs`（`danmaku_build` / `merged_to_item`）+ `src/prefs/danmaku.rs`。

文件简写（全部在 `pakkujs/` 下）：

| 简写 | 路径 | 职责 |
|---|---|---|
| **W** | `similarity/repo-cpp/src/main.cpp` | 相似度内核（C++ → WASM） |
| **CS** | `core/combine_worker.ts` | 归一化（taolu）+ 预筛 + 聚类驱动 |
| **PC** | `core/post_combine.ts` | 代表选取 + 文本标记 + 放大/缩小/丢弃 |
| **SC** | `core/scheduler.ts` | 分段调度 + 跨分片去重 |
| **CF** | `background/config.ts` | 全部默认参数 |
| **SB** | `similarity/similarity_stub.ts` | WASM ABI（位打包 / 计数器） |
| **Q** | `core/queue.ts` | 活动簇队列 |
| **MG** | `similarity-gen.js`（由 `repo-cpp/CMakeLists.txt` + `pre.js` 产出） | — |

**只读分析，本轮未修改 pakku.js 与 bili-rs 任何代码。**

---

## 0. 一句话结论

pakku 的"弹幕合并"不是"去重"，而是 **6 个正交阶段**：分段下载 → 文本归一化预筛 → 时间窗聚类（4 级判定）→ 跨分片去重 → 代表选取 + 标记 + 放大 → 密度后处理（缩小/丢弃/转滚动）。bili-rs 现在只有**第 1、2、3、5 阶段的部分能力，且第 5 阶段的用户可见输出（条数标记格式）与放大曲线都与 pakku 不同**——这正是"看不出效果"的根因（见 §6）。

---

## 1. 算法全貌

### 1.1 数据结构

```
DanmuObject                       CF 之外的入口模型（types.ts:10-32）
  time_ms / mode / fontsize / color / sender_hash / content
  sendtime / weight / id / pool / extra{proto_*}
  ↑ XML 入口把 weight 硬编成 10（interface_xml.ts:46）；proto 入口取真实 weight

DanmuIr                           CS:5-10（聚类的工作单元）
  obj: DanmuObject   原始条目（要输出）
  str: string        **归一化后**的文本（只用于相似度，不输出）
  ptr_idx: int       本分片非负；next 分片为 -1-idx（CS:124-126）
  sim_reason: string 'ORIG' | '==' | '≤3' | 'P≤2' | '45%'

DanmuCluster                      types.ts:68-72（聚类结果）
  peers: DanmuObjectPeer[]   含 pakku.sim_reason
  desc: string[]             中文说明（诊断/tooltip 用）
  chosen_str: string         代表文本（**归一化前的原文**）

DanmuObjectRepresentative         types.ts:40-46（最终产出）
  …DanmuObject + pakku{peers, desc, disp_str}
  count 不在结构里 —— 条数写进 content（见 §1.4）

UnorderedContainer<T>             W:30-54
  vector<pair<T,ushort>> data   只存非零项（稀疏频次表）
  int length                    频次之和（**不是**去重后的键数！）
  用 ed_a[] 做"键 → 下标+1"的临时索引，cleanup() 清零
DanmuCacheline                    W:66-122
  orig / str / pinyin / gram    四个容器
  peers: vector<ulong>          该条目在 precise_matcher 里的哈希键（析构时擦除）
Cluster（JS 侧隐式）              CS:271  nearby_danmus: Queue<DanmuIr[]>
  **就是 DanmuIr[] 本身**，没有单独的簇对象；簇首 = 数组第 0 个元素
```

### 1.2 六个阶段与调用点

```
[Scheduler.start]                                    SC:386-441
  ├─ init_worker_pool()  → 取 similarity-gen.wasm     SC:352-361
  └─ perform_ingress(cb)：
       ├─ userscript 'pakku_before'（可选）            SC:402-415
       ├─ chunk.objs.sort(by time_ms)                 SC:417   ← 宿主负责排序
       ├─ chunks_in.set(idx, chunk)
       └─ try_start_combine(idx-1); try_start_combine(idx)   SC:423-424
                                                       SC:164-228
  ├─ 取 next_chunk 且**只保留 time_ms < 本分片末条+THRESHOLD*1000 的前缀**
  │                                                   SC:177-181
  ├─ worker.do_combine(chunk, next_chunk_filtered, config)   CS:128-322
  └─ 存 clusters / deleted_chunk → try_start_postproc(segidx, segidx+1)  SC:226-227
                                                       SC:230-273
  ├─ post_combine(clusters, prev_clusters, chunk, config, stats, deleted)  PC:140-401
  ├─ userscript 'pakku_after'（可选）                  SC:252-265
  └─ 存 chunks_out → try_serve_egress()
                                                       SC:275-298
  └─ perform_egress：把 chunks_out 按 idx 拼成 XML / protobuf
```

**关键点**：`try_start_combine` 需要 **本分片 + 下一分片** 都在手，因此聚类是"边下边算"的，但每个分片的聚类都**前瞻到下一分片的前缀**——这让"恰好跨分片边界的同一波刷屏"仍能合并，且由 `post_combine` 的去重逻辑保证它**只输出一次**（SC:177-181 + SC:226-227 + PC:158-188 三处配合）。

### 1.3 阶段 A：文本归一化（CS:12-71）

#### A.1 尾部标点集（CS:12）

```
. 。 , ， / ? ？ ! ！ … ~ ～ @ ^ 、 + = - _ ♂ ♀ ' '（ASCII 空格 U+0020）
```
共 22 个。**不含** `;` `:` `：` `；` `"` `'` `#` `$` `%` `&` `*` `(` `)` `[` `]` `{` `}` `|` `\` `` ` `` `<` `>` `\u3000`。

#### A.2 宽度折叠表（CS:15-26）

`WIDTH_TABLE` 共 **90 条**（逐行数一致；实测该表**恰好缺 5 个全角 ASCII 槽位**）：

| 缺失槽位 | 后果（**必须复刻，别"修"**） |
|---|---|
| `U+FF01 ！` | `你好！` → 尾标点剥离时 `！`∈ENDING_CHARS 先被剥，故**观察不到** |
| `U+FF0C ，` | `，`∈ENDING_CHARS，同上观察不到 |
| `U+FF1A ：` | `你好：` → 折宽**未命中** → 保留全角 `：`（`：`∉ENDING_CHARS） |
| `U+FF1B ；` | `你好；` → 保留全角 `；` |
| `U+FF1F ？` | `？`∈ENDING_CHARS，观察不到 |

另含 **5 条 ASCII→全角逆向条目**（CS:16/18/19 行内的 `;`→`；`、`:`→`：`、`,`→`，`、`?`→`？`、`!`→`！`）：

- `？` `！` `，` 的逆向可观察影响为 0（同因：这三个全角符号会被剥掉）；
- **`;` / `:` 的逆向映射才是真正的语义来源**：`你好;` → `你好；` → 不剥 → 保留 `；`。
  `U+FF1A/U+FF1B` 缺前向映射 + ASCII `:`/`;` 有逆向映射 = pakku 故意的"分号冒号归一到全角"。

> **实测等价性**：bili-rs 的全角折叠（`danmaku_merge.rs:169-180`，整个 `U+FF01..=U+FF5E` 减 `0xFEE0`，
> 另加 `U+3000/3001/3002`）与 pakku 上述"缺 5 槽 + 5 逆向"在**全部可观察输出上等价**——
> 三个"观察不到"的缺口被剥尾掩盖，而 `:`/`;` 两侧都归到全角。**这一项不是差异。**
> 唯一实质不同见 §6-D1（`U+FF0E ．` 与 `U+3002 。`）。

#### A.3 归一化流水线（CS:35-70），顺序是规格的一部分

| 步 | 代码 | 操作 | 备注 |
|---|---|---|---|
| 0 | CS:36 | `const len = inp.length` | **UTF-16 code unit 数**（emoji 算 2） |
| 1 | CS:39-44 | `while(ENDING_CHARS.has(inp.charAt(len-1))) len--` | 从尾部连续剥 |
| 1' | CS:42-43 | `if(len===0) len = inp.length` | **兜底**：全标点串不被清空 |
| 2 | CS:46-53 | `TRIM_WIDTH`：对 `[0,len)` 逐字符查 `WIDTH_TABLE`，未命中保留 | **先剥尾、后折宽** |
| 2' | CS:52 | `TRIM_WIDTH=false` 时 `text = inp.slice(0, len)` | |
| 3 | CS:55-57 | `text.replace(/[ 　]+/g,' ')` 再 `.replace(/([㐀-鿿＀-￯]) (?=[㐀-鿿＀-￯])/g,'$1')` | `[ \u3000]+` → 单空格；CJK 之间的一个空格删掉 |
| 4 | CS:59-67 | `FORCELIST` 正则逐条 `.test()` → 命中就 `.replace()` | `FORCELIST_BREAK_ON_MATCH` 控制是否继续 |
| — | CS:69 | 返回 `[taolu_matched, text]` | 布尔量只用于统计/单条回写 |

正则原文（CS:13-14）：
```ts
const TRIM_EXTRA_SPACE_RE = /[ 　]+/g;
const TRIM_CJK_SPACE_RE   = /([\u3000-\u9FFF\uFF00-\uFFEF]) (?=[\u3000-\u9FFF\uFF00-\uFFEF])/g;
```
**注意字符类含 `\uFF00-\uFFEF`**（全角符号区 / 半角片假名）。CJK 空格删除用**前瞻**，一次
`replaceAll` 内可连续删除（`你 好 吗` → `你好吗`）。

**pakku 没有做的事**：不转小写、不做 2-gram、不做 emoji 特殊处理、**没有 `^23{2,}$` / `^6{3,}$` 的独立规整步骤**
——那两条规则在 pakku 里是 `FORCELIST` 的**默认配置项**（CF:20-21），只在"整串匹配"等价时生效。

#### A.4 FORCELIST / 白名单 / 黑名单（CS:28-105）

```ts
FORCELIST   : [pattern, repl][]   → new RegExp(pattern, 'uig') 逐条 replace   CS:32
WHITELIST   : [pattern, _][]      → new RegExp(pattern, 'ui')  .test()          CS:74
BLACKLIST   : [is_regexp, pat][]  → 字符串项 lowercase 后 includes；正则项 test CS:83
```
- **FORCELIST**（CF:20-21 默认）：`[/^23{2,}$/ → "23333"]`、`[/^6{3,}$/ → "66666"]`。
  `FORCELIST_CONTINUE_ON_MATCH` 默认 **true**（= `FORCELIST_BREAK_ON_MATCH=false`，**不**break，继续试下一条）。
  `FORCELIST_APPLY_SINGULAR` 默认 **false** → **`str` 被改写（用于聚类），但 `obj.content` 保持原文**
  （CS:248-256）。这就是"2333 和 23333 能合，但显示的是原始文本"的机制。
- **WHITELIST** 默认 `[]` → 恒 `false`。命中 → **不参与合并**并单独输出，`desc=['命中白名单']`（CS:238-244）。
- **BLACKLIST** 默认**不再存在于 DEFAULT_CONFIG**（CF:137 在 0→1 迁移里 `delete config.BLACKLIST`），
  但运行期仍读 `config.BLACKLIST`（CS:83）→ 现代版本下**恒空，恒不删**。
  非空时：命中即**整条删除**并记 `deleted_chunk`（`pakku.deleted_reason='命中黑名单：…'`），**不给任何输出**（CS:222-237）。
  ⚠️ `CS:83` 那句有 bug：三元 `x[0] ? new RegExp(x[1]) : x[1].toLowerCase()` 写反了 `new RegExp(x[0])` 的意图，
  但**因默认恒空而不可达**，移植时按"is_regexp ? RegExp(pattern) : lowercase(pattern)"实现即可，不必复刻 bug。

#### A.5 模式 / 类型预筛（CS:181-266）

按顺序判，命中即**独立成簇输出**（`apply_single_cluster(idx, obj, desc)`）或**删除**：

| # | 条件 | 默认 | 行为 | 行 |
|---|---|---|---|---|
| 1 | `!PROC_POOL1 && pool===1`（字幕） | `PROC_POOL1=false` → 跳过 | 单条输出 + `desc='已忽略字幕弹幕，可以在选项中修改'` | CS:184-190 |
| 2 | `!PROC_TYPE7 && mode===7`（高级） | `PROC_TYPE7=true` → 处理 | 单条输出 + `'已忽略特殊弹幕…'` | CS:191-197 |
| 3 | `!PROC_TYPE4 && mode===4`（底部） | `PROC_TYPE4=true` → 处理 | 单条输出 + `'已忽略底部弹幕…'` | CS:198-204 |
| 4 | `mode===8`（代码） | 无条件跳过 | 单条输出 + `'代码弹幕'` | CS:205-211 |
| 5 | `mode===9`（BAS） | 无条件跳过 | 单条输出 + `'BAS 弹幕'` | CS:212-218 |
| 6 | 黑名单命中 | 空 | **删除，无输出** | CS:222-237 |
| 7 | 白名单命中 | 空 | 单条输出 + `'命中白名单'` | CS:238-244 |

**显示文本的抽取**（CS:220）：`mode===7 && content[0]==='['` 时 `JSON.parse(content)[4]`（try/catch 兜底原文），
然后 `trim_dispstr`（CS:107-109：删 CR/LF/TAB + `.trim()`）。

### 1.4 阶段 B：相似度判定（W:186-244）—— 4 级，顺序固定

`check_similar_single(p, q)`，**命中即返回**：

| 级 | 代号 | 判据 | 精确条件 | 行 |
|---|---|---|---|---|
| 0 | 前置 | `!cross_mode && p.mode !== q.mode` | `cross_mode=false` 时不同 mode 直接否 | W:187-188 |
| 1 | `combined_identical` | `p.orig == q.orig` | **逐 UTF-16 单元的数组相等**（原始未归一化文本！） | W:198-199 |
| 2 | `combined_edit_distance` | 字符频次差 ≤ 阈值 | 见下 | W:204-214 |
| 3 | `combined_pinyin_distance` | 拼音频次差 ≤ 阈值 | 仅 `use_pinyin` | W:218-228 |
| 4 | `combined_cosine_distance` | `100·cos ≥ max_cosine` | `max_cosine ≤ 100` 才启用 | W:232-241 |

#### B.1 距离级的精确阈值（W:204-214）

```cpp
bool calc_edit_dis = std::abs(p.str.length - q.str.length) <= config.max_dist;  // ① 长度快筛
if(calc_edit_dis) {
    edit_dis = edit_distance(p.str, q.str);
    if( (len_sum < config.min_danmu_size)
          ? edit_dis <  config.max_dist * len_sum / config.min_danmu_size   // ② 整数除法！
          : edit_dis <= config.max_dist )
        return sim_result(combined_edit_distance, edit_dis, idx_delta);
}
```
- `len_sum = p.orig.size() + q.orig.size()`（**UTF-16 单元数**，W:193-194）
- `config.min_danmu_size = max(1, max_dist*2)`（W:255）→ 默认 `max_dist=5` 时 = **10**
- ① 是 `<=`（与下游 PiliNara 的严格 `<` **不同**，见 §6-D7）
- ② 是 **C++ 整数除法（向下取整）** + 严格 `<`：
  `edit_dis < 5*len_sum/10` → `len_sum=3` 时 `5*3/10 = 1` → 要求 `edit_dis < 1` → **只能为 0**
- `edit_distance`（W:126-145）**不是编辑距离**：把两侧频次表逐键相减取绝对值再求和 = **bag distance**，
  O(n) 而非 O(n²)，代价是"换序不计代价"（`AB` vs `BA` = 0）

#### B.2 拼音级的精确阈值（W:218-228）

同 B.1 的折算，但长度用 **`pinyin.length`**（拼音 token 数，含多音字展开）。
快筛 `|Δlen| <= max_dist`（`<=`，同为 pakku 侧语义）。

#### B.3 余弦级的守卫与公式（W:232-241 + W:147-171）

```cpp
bool calc_cosine_sim = config.max_cosine <= 100 && !(
    calc_edit_dis && edit_dis >= len_sum     // 无公共字符守卫
);
if(calc_cosine_sim) {
    int cosine_sim = 100 * cosine_distance(p.gram, q.gram);
    if(cosine_sim >= config.max_cosine) return sim_result(combined_cosine_distance, cosine_sim, idx_delta);
}
```
- **守卫用 `>=`**（与 bili-rs 的 `dist >= (la+lb)` 语义一致 ✓）
- `cosine_distance` 返回的是 **`x²/(y·z)`**（W:170），**不是** `x/√(y·z)`。对已归一化向量两者相等，
  但 pakku 用 `float` 中间值：`(float)x * x / y / z` → 左结合，**先乘 x 再除 y 再除 z**，有浮点误差。
  取整方式为 C++ 浮点→int 的**截断**。bili-rs 用整数 `100*x*x/(y*z)`（向下取整，`min(100)`）→ **等价**
- `gram` 定义（W:112-120）：`gram = (prev % 1007) * 1007 + (cur % 1007)`，`prev` 初值 = **最后一个字符**
  （首尾环绕），遍历 `orig` 全部字符 → **gram 数 = 字符数**（单字符也产生 1 个）
- `max_cosine > 100` → 该级**关闭**（且 `gram` **根本不构建**，W:112 的先决条件）

#### B.4 ABI：单次核对的完整流程（W:246-305）

```cpp
uint check_similar(uint mode, uint index_l) {
    uint index_r = nearby_danmu.size();
    DanmuCacheline p(config.str_buf, mode, index_r);          // 新条目（此时未入库）
    ulong h = precise_matcher_hash(str_buf, cross_mode ? 0 : mode);

    for(; config.dispose_idx < index_l; config.dispose_idx++)  // 释放过窗条目
        nearby_danmu[config.dispose_idx].dispose();            // → 从 precise_matcher 擦除

    if(index_l + MAX_IDX_RANGE < index_r) index_l = index_r - MAX_IDX_RANGE;  // 索引上界夹住

    auto it = precise_matcher.find(h);
    if(it != precise_matcher.end()) {                          // ① 哈希快路径
        uint idx = it->second;
        if(idx >= index_l && idx < index_r) {
            uint res = check_similar_single(p, nearby_danmu[idx]);
            if(res) return (res & ((1u<<30)-1)) | (combined_identical << 30);  // 强制改写为 identical
        }
    }
    for(uint idx = index_l; idx < index_r; idx++) {            // ② 线性扫描
        uint res = check_similar_single(p, nearby_danmu[idx]);
        if(res) { precise_matcher[h] = idx; return res; }      // 命中才写哈希（"锚点"）
    }
    if(!config.index_r_lock) {                                 // ③ 未命中：入库（仅本分片阶段）
        precise_matcher[h] = index_r;
        nearby_danmu.push_back(std::move(p));
    }
    return 0;
}
```
- `precise_matcher` 是 `unordered_map<ulong, uint>` **单槽**（不是多槽）：哈希碰撞时用它做"先试一个"，
  失败再线性扫。
- **哈希键**：`precise_matcher_hash`（W:58-64）先按 `mode` 播种，再逐字符
  `ret ^= c + 0x9e3779b9 + (ret<<6) + (ret>>2)`。`cross_mode=true` 时**模式不参与哈希**（`mode` 传 0）。
- `MAX_IDX_RANGE = (1<<19)-3`、`MAX_DIST_PACK = (1<<11)-3`（W:180-181），结果位打包：
  `reason << 30 | min(dist, MAX_DIST) << 19 | idx_delta`。`sim_result` 里的 `idx_delta = p.idx - q.idx`（W:190）。
- **③ 入库被 `index_r_lock` 关闭**（W:300-303）：`begin_index_lock()`（W:263-265）之后，
  next 分片的条目**只能并入已有簇，不能自己开新簇**——否则本分片已"定稿"的簇会被漏掉。

### 1.5 阶段 C：聚类（CS:271-321）

```ts
let nearby_danmus = new Queue<DanmuIr[]>();         // 活动簇队列，簇首=第 0 个元素
const THRESHOLD_MS = config.THRESHOLD * 1000;       // 默认 30 → 30000ms

for(let dm of danmus) {                             // 本分片条目，已按 time_ms 升序
    while(true) {                                   // ① 淘汰过窗簇
        let peeked = nearby_danmus.peek();
        if(peeked===null || dm.obj.time_ms - peeked[0].obj.time_ms <= THRESHOLD_MS) break;
        apply_cluster(peeked); nearby_danmus.pop();
    }
    let sim = detect_similarity(dm.str, dm.obj.mode, nearby_danmus.index_l, ret.stats);
    if(sim!==null) {                                // ② 并入已有簇
        let candidate = nearby_danmus.storage[nearby_danmus.index_r - sim.idx_diff];
        dm.sim_reason = sim.reason; candidate.push(dm);
    } else {                                        // ③ 开新簇
        nearby_danmus.push([dm]);
    }
}
```
- **时间窗基准 = 簇首条目的 `time_ms`**（`peeked[0]`），**不是**上一条、也不是簇末条。
- 淘汰条件是 `diff > THRESHOLD_MS` → **恰好等于窗口的仍合并**（`<=` 留在队列）。
- **簇首永不更换**：比对恒对 `peeked[0]`（`nearby_danmus.storage[index_l + k]` 中 `k=0` 那个），
  通过 `check_similar_single(p=新条目, q=簇首)` 判定。
- `apply_cluster`（CS:144-175）在**淘汰时**才调用 → 簇的产出顺序 = 簇首时间顺序。
- **簇内代表文本 `chosen_str`**（CS:151-173）：
  ```
  ① 按 ir.str（归一化文本）逐条累加 text_cnts，追踪 most_cnt / most_texts
  ② most_text = select_median_length(most_texts)   // CSS:111-118：按 length 升序取 sorted[⌊n/2⌋]
  ③ desc = most_cnt>1 ? ['采用了出现 N 次的文本'] : []
  ```
  ⚠️ **`irs.length===1` 时走 `apply_cluster` 的另一分支**：`chosen_str = irs[0].obj.content`（CS:145-150），
  即**单条簇不经过中位长度选择**。
  ⚠️ `select_median_length` 用 `String.prototype.sort` **原地排序** `strs`（其实是 `most_texts` 的引用），
  在长度相同时依赖引擎排序稳定性 → 并列时结果**不保证确定**。移植时需定一个确定规则（建议字典序）。

### 1.6 阶段 D：跨分片去重（PC:158-188）

```ts
// 1) 收集 prev 分片里"与本分片首条相隔 < THRESHOLD"的簇的全部 peer id
let ids_included_in_prev = new Set<string>();
let max_included_time = -1;
for(let i = prev_input_clusters.length-1; i >= 0; i--) {
    let c = prev_input_clusters[i];
    if(c.peers[0].time_ms < FIRST_TIME_MS - THRESHOLD_MS) break;   // 已按簇首时间序，可提前退出
    for(let p of c.peers) { ids_included_in_prev.add(p.id); max_included_time = Math.max(max_included_time, p.time_ms); }
}
// 2) 本分片每个簇：若簇首时间 < max_included_time，剔除已在 prev 出现过的 id
for(let c of input_clusters) {
    if(c.peers[0].time_ms < max_included_time) {
        let new_peers = c.peers.filter(p => !ids_included_in_prev.has(p.id));
        if(new_peers.length===0) continue;                          // 整簇都被上次输出过 → 本分片不输出
        if(new_peers.length!==c.peers.length) {
            c.desc.push(`已去除包含在上个分片中的 ${c.peers.length-new_peers.length} 条弹幕`);
            c.peers = new_peers;
        }
    }
    …产出…
}
```
**这是"跨分片的那一波不会重复出现"的唯一机制**，依赖 `DanmuObject.id`（XML `attr[7]`，protobuf `dmid`）。
`max_included_time` 初始 `-1` → prev 为空时恒不触发。

### 1.7 阶段 E1：代表选取（PC:190-206）

```ts
let _rep_dm = c.peers[Math.min(Math.floor(c.peers.length * config.REPRESENTATIVE_PERCENT / 100), c.peers.length-1)];
let rep_dm = { ..._rep_dm, content: c.chosen_str, extra: {...}, pakku: {peers, desc, disp_str: ''} };
```
- 位置：`floor(n * percent / 100)`，再 `min(n-1)`；默认 `percent=20`
- 文本：`c.chosen_str`（§1.5，来自**归一化后的 `ir.str`**，但值本身是原文）
- **`c.peers` 是 `DanmuObjectPeer[]` 且是原对象的浅拷贝**（`{..._rep_dm}`）——`peers` 里存的是原引用

### 1.8 阶段 E2：mode 提升 / 字号 / 权重（PC:208-244）

```ts
let max_dm_size = rep_dm.fontsize;      // 注意：从代表位置的 fontsize 起算
let max_weight  = rep_dm.weight;
let max_mode    = rep_dm.mode;
let tot_likecount = 0;
for(let p of c.peers) {
    max_weight = Math.max(max_weight, p.weight);
    if(p.fontsize < 30) max_dm_size = Math.max(max_dm_size, p.fontsize);   // ← 只看 <30 的
    if(p.mode===4) max_mode = 4;                                            // 底部最优先
    else if(p.mode===5 && max_mode!==4) max_mode = 5;                       // 顶部次之
    tot_likecount += (p.extra.proto_likecount || 0);
}
build_text(c, rep_dm);                                                   // ← 见 §1.9
if(config.MODE_ELEVATION) rep_dm.mode = max_mode;                         // 默认 true
rep_dm.fontsize = max_dm_size;
rep_dm.weight = max_weight;
if(tot_likecount) rep_dm.extra.proto_likecount = tot_likecount;
```
- 字号：`max_dm_size` 起点是**代表位置**的 fontsize，然后只被 `fontsize<30` 的 peer 抬高
  → 效果 = "取簇内 `fontsize<30` 中最大者，与代表位置取 max"。**≥30 的大字号不参与抬高**（有意为之：
  避免用户自己调的大字污染合并结果）。
- mode 提升：底部(4) > 顶部(5) > 其他（含滚动 1/6）。**默认开启**。
- 权重取簇内最大；`proto_likecount` 取簇内**和**。

### 1.9 阶段 E3：条数标记与显示文本（PC:44-120）★

```ts
const SUBSCRIPT_CHARS = [0..9].map(x => String.fromCharCode(0x2080 + x));   // ₀₁₂₃₄₅₆₇₈₉
function to_subscript(x) { … }                       // PC:46-53，十进制逐位

function make_mark_meta(config) {
    const MARK_THRESHOLD = config.MARK_THRESHOLD;
    if(config.DANMU_MARK==='off') return (text, cnt) => text;
    let make_cnt = config.DANMU_SUBSCRIPT
        ? (cnt) => `₍${to_subscript(cnt)}₎`           // ← 默认
        : (cnt) => `[x${cnt}]`;
    return config.DANMU_MARK==='suffix'
        ? (text, cnt) => cnt > MARK_THRESHOLD ? text + make_cnt(cnt) : text
        : (text, cnt) => cnt > MARK_THRESHOLD ? make_cnt(cnt) + text : text;
}
```

| 配置 | 默认 | 效果 |
|---|---|---|
| `DANMU_MARK` | **`'prefix'`** | 开头 / 结尾 / 不显示 |
| `MARK_THRESHOLD` | **1** | `cnt > 1` 才显示（**不是** `cnt > 7`） |
| `DANMU_SUBSCRIPT` | **true** | `₍₅₎文本` / 否则 `[x5]文本` |

- **默认可见形式：`₍₁₂₃₎文本`**（下标数字，前缀）。`options.html:410-411` 的原文：
  `数量标记显示成下标：` ／ `<code>₍₂₎就像这样</code>`，`<code>[x2]而不是这样</code>`。
  仓库自带截图 `pakkujs/page/img/danmu-prefix.png` 显示的就是 `(27)万恶之…` / `(9)波澜哥永不过…` / `(6)波澜每日一…`。
- **`cnt <= MARK_THRESHOLD` 时文本完全不改**——这与"放大"是**两个独立开关**：
  门槛内不放大、但**照样标条数**（默认 `MARK_THRESHOLD=1` → 合并 2 条就标）。
- `build_text`（PC:104-120）：`mode===7 && content[0]==='['` 时解析 JSON 数组、只对 `[4]` 元素加标记后
  重新 `JSON.stringify`；否则直接改 `content`。**两条路径最后都写 `pakku.disp_str = trim_dispstr(content)`**。
- **`content` 被就地改写**，而 `content` 就是出口文本（`interface_xml.ts:79` `createTextNode(d.content)`；
  `interface_protobuf.ts:89` `"text": item.content`）→ **播放器直接渲染带标记的 content，不需要额外渲染层**。
- 连带：`DANMU_MARK!=='off' && peers.length>MARK_THRESHOLD` 时清掉 `extra.proto_animation`
  （PC:246-250，"合并过的弹幕去掉特效"）。

### 1.10 阶段 E4：放大（PC:12-15, 237-244）★

```ts
const MATH_LOG5 = Math.log(5);
function calc_enlarge_rate(count) {           // PC:13-15
    return count <= 5 ? 1 : (Math.log(count) / MATH_LOG5);
}
…
if(config.ENLARGE) {                          // 默认 true
    let enlarge_rate = calc_enlarge_rate(c.peers.length);
    rep_dm.fontsize = Math.ceil(rep_dm.fontsize * enlarge_rate);   // ← ceil 到整数
    if(enlarge_rate > 1.001) {
        c.desc.push(`已放大 ${enlarge_rate.toFixed(2)} 倍：合并数量为 ${c.peers.length}`);
        stats.modified_enlarge++;
    }
}
```

**门槛 = `count <= 5` → rate 恒 1.0；`count >= 6` 才开始放大。对数底 = 5（写死）。**
`options.html:416` 的用户文档原文：**"超过 5 条弹幕被合并后字号将相应变大，避免内容被忽略"**。

**完整曲线（`rate = ln(count)/ln(5)`，末列是按 B 站标准字号 25 的 `ceil` 结果）**：

| count | rate | ×25 → ceil |
|---:|---:|---:|
| 5 | 1.0000 | 25 |
| 6 | 1.1133 | 28 |
| 7 | 1.2091 | 31 |
| 8 | 1.2920 | 33 |
| 10 | 1.4307 | 36 |
| 20 | 1.8614 | 47 |
| 30 | 2.1133 | 53 |
| 40 | 2.2920 | 58 |
| 50 | 2.4307 | 61 |
| 100 | 2.8614 | 72 |
| 256 | 3.4454 | 87 |
| 500 | 3.8614 | 97 |
| 1000 | 4.2920 | 108 |
| 3125 | 5.0000 | 125 |

- **无上限**：一直涨（用户不会遇到，但公式上 `count→+∞` 时 rate→+∞）。
- **`Math.ceil` 在"整条弹幕的最终字号"上做**（`ceil(fontsize * rate)`），不是先算倍率再乘。
  后果：小放大常被整数化吃掉一部分（6 条时 `25*1.1133=27.8→28`，+3px）。
- **只改 `fontsize`，不改 `content`**；`disp_str` 不变。
- 与 PiliNara/ bili-rs 的 **`enlarge_threshold`（默认 7）是 bili-rs 自造的额外门槛**，
  pakku **没有**这个独立参数——它的门槛**就是 5**（写死在 `calc_enlarge_rate` 里）。

### 1.11 阶段 E5：密度后处理（PC:17-19, 122-138, 256-393）

全部由 `need_dispval = SHRINK_THRESHOLD>0 || DROP_THRESHOLD>0 || POPUP_BADGE==='dispval'` 门控。
**三个默认值都是"关"**（`SHRINK_THRESHOLD=0`、`DROP_THRESHOLD=0`、`POPUP_BADGE='percent'`）
→ **默认完全不跑**。这是 pakku 里最重的一段，但对"原样复刻默认行为"**不是必做项**。

```ts
export function dispval(d) {                  // PC:87-99
    text_length = pakku.disp_str ? (disp_str.length - count_small_chars(disp_str)/2) : d.content.length;
    return Math.sqrt(text_length) * Math.pow(Math.max(Math.min(d.fontsize/25, 2.5), .7), 1.5);
}
const DISPVAL_TIME_THRESHOLD = 5000;          // PC:17
const DISPVAL_POWER = 0.35, SHRINK_MAX_RATE = 1.732;   // PC:18
const WEIGHT_DROPPED = -114514;               // PC:19
```
- **权重分布**（PC:263-278）：`weight` 夹到 `[1,11]`，做累积分布，再
  `weight_distribution[i] = ((cum[i]+cum[i+1])/2)^3` —— 给 `judge_drop` 当"高权重弹幕保护"用。
- **`judge_drop`**（PC:122-138）：
  ```
  drop_rate = (dispval-threshold)/threshold + .25
            - weight_distribution[max_weight-1]/4
            - (sqrt(peers.length)-1)/5
            - sqrt(tot_likes)/8
  丢弃 ⟺ drop_rate >= 1 或 (drop_rate > 0 且 Math.random() < drop_rate)
  ```
  ⚠️ **含随机数** → 不可复现（移植时若要做"原样复刻"，必须把这个随机性显式化，见 §5.3）。
- **缩小**（PC:349-354）：`onscreen_dispval > SHRINK_THRESHOLD` 时
  `shrink_rate = min(pow(onscreen, 0.35)/pow(threshold, 0.35), 1.732)`，`fontsize /= shrink_rate`
- **转滚动**（PC:363-375，`SCROLL_THRESHOLD` 默认 **1200**，`0`=禁用）：
  mode 4/5 弹幕在 `20px 黑体` 下量文字宽度并按 `size/20` 缩放；`> SCROLL_THRESHOLD` 时
  `mode=1`、`content = ('↓'|'↑') + content`、`disp_str` 同步加前缀
- **彩色弹幕**：`extra.proto_attr & 4` 时 `proto_colorful = 0`（PC:378-380）
- **`TAKEOVER_AIJUDGE`**（默认 false）：把所有权重抬到 ≥10（PC:390-393）

### 1.12 阶段 F：参数与默认值（CF:4-56，完整）

| 参数 | 默认 | 作用域 | 说明 |
|---|---|---|---|
| `THRESHOLD` | **30** | 聚类 | **秒**；窗口 = `THRESHOLD*1000` ms；`scheduler` 的前瞻前缀也用同一个值 |
| `MAX_DIST` | **5** | 相似度 | 距离级上限（W 的 `max_dist`） |
| `MAX_COSINE` | **45** | 相似度 | 余弦阈值（百分整数），`>100` 关闭该级 |
| `TRIM_PINYIN` | **true** | 归一化 | = W 的 `use_pinyin`（**注意这个命名**） |
| `TRIM_ENDING` | **true** | 归一化 | 剥尾部标点 |
| `TRIM_SPACE` | **true** | 归一化 | 压空格 / 删 CJK 内部空格 |
| `TRIM_WIDTH` | **true** | 归一化 | 宽度折叠 |
| `FORCELIST` | `[["^23{2,}$","23333"],["^6{3,}$","66666"]]` | 归一化 | |
| `FORCELIST_CONTINUE_ON_MATCH` | **true** | 归一化 | 命中后**继续**试下一条 |
| `FORCELIST_APPLY_SINGULAR` | **false** | 归一化 | 是否把改写结果写回 `obj.content` |
| `WHITELIST` | `[]` | 过滤 | |
| `CROSS_MODE` | **true** | 相似度 | ⚠️ **pakku 默认允许跨模式合并**（PiliNara/ bili-rs 默认 false） |
| `PROC_TYPE7` | **true** | 预筛 | 处理 mode 7 |
| `PROC_TYPE4` | **true** | 预筛 | 处理 mode 4 |
| `PROC_POOL1` | **false** | 预筛 | 不处理 pool 1（字幕） |
| `DANMU_MARK` | **`'prefix'`** | 显示 | |
| `MARK_THRESHOLD` | **1** | 显示 | `cnt > 1` 就标 |
| `DANMU_SUBSCRIPT` | **true** | 显示 | 下标形式 |
| `ENLARGE` | **true** | 显示 | |
| `SHRINK_THRESHOLD` | **0** | 后处理 | 关 |
| `DROP_THRESHOLD` | **0** | 后处理 | 关 |
| `MODE_ELEVATION` | **true** | 显示 | 合并后尽量显示为固定弹幕 |
| `REPRESENTATIVE_PERCENT` | **20** | 显示 | |
| `SCROLL_THRESHOLD` | **1200** | 播放器增强 | 宽于 1200px 的顶部/底部转滚动 |
| `TAKEOVER_AIJUDGE` | false | 实验室 | |
| `COMBINE_THREADS` | **3** | 性能 | worker 池大小 |
| `POPUP_BADGE` | `'percent'` | 其他 | |
| `READ_PLAYER_BLACKLIST` | true | 其他 | |
| `USERSCRIPT` | null | 扩展 | |

**取值域（配置迁移/校验，CF:104-130）**：`THRESHOLD ∈ [-1,180]`、`MAX_DIST ≥ 0`、
`MAX_COSINE ≥ 0`、`MARK_THRESHOLD ≥ 1`、`REPRESENTATIVE_PERCENT ∈ [0,100]`、`SCROLL_THRESHOLD ≥ 0`。
`options.html` 的滑杆/选择项：`shrink/drop` ∈ {0 禁用, 120 轻微, 75 中等, 50 强力}，
`representative-percent` ∈ {0,20,50}，`danmu-mark` ∈ {suffix,prefix,off}。

### 1.13 W ABI 要点（SB:8-86）

- `MAX_STRING_LEN = 16005`（SB:8）→ 每次 `_malloc(16005*2+7)`，`ptr_buf` 对齐到 ushort。
- `module.stringToUTF16(str, ptr_buf, MAX_STRING_LEN*2)`（SB:48）→
  **文本超 16005 个 UTF-16 单元会被截断**，且**没有显式 NUL 终止**（`stringToUTF16` 会写 NUL，但截断时
  最后 2 字节可能被覆盖）。**移植时用 Rust 的 `String` 即可，无需复刻这个上限**（标注为"已知差异"）。
- 位打包（SB:64-66）：`reason = ret >>> 30`、`dist = (ret >>> 19) & ((1<<11)-1)`、`idx_diff = ret & ((1<<19)-1)`。
- `reason_str` 映射（SB:69-83）：`'=='` / `'≤'+dist` / `dist+'%'` / `'P≤'+dist` —— **这是 tooltip 上显示的相似度原因**
  （`injected/panel.ts:319` 渲染 `p.pakku.sim_reason`）。

---

## 2. 差异表（核心产出）

图例：**缺失** = pakku 有、bili-rs 完全没有；**简化** = 有但实现/语义不同；**参数不同** = 机制同、默认值不同；
**等价** = 无需动作；**有意差异** = 已声明且合理。

| # | 维度 | pakku.js 怎么做 | bili-rs 现在怎么做 | 差异性质 | 补齐要做什么 |
|---|---|---|---|---|---|
| **D1** | **条数标记格式** | `content` 就地改写：`₍₅₎文本`（prefix+subscript，默认）；`MARK_THRESHOLD=1` ⇒ **合并 2 条就标**（PC:44-74, 117；CF:30-32） | 引擎**不改文本**，只给 `show_count` 标志；宿主拼 `format!("{} ×{}", content, count)` → **`哈哈哈哈 ×3`**（`video.rs:1432-1436`，测试断言 `video.rs:292/303/313/320/339`） | **简化**（格式完全不同） | 宿主 `merged_to_item` 改格式；引擎加"标记方式/位置/阈值"字段 |
| **D2** | **放大门槛** | `count <= 5` 不放大（**硬编码在公式里**），`count>=6` 起 `ln(n)/ln(5)`（PC:12-15） | `enlarge_threshold` 默认 **7**，倍率 `ln(n)/ln(7)`（`danmaku_merge.rs:679-685`） | **参数不同**（机制同，两个参数都不同） | 门槛默认改 5、对数底改 5.0；门槛仍可作为**可选**扩展保留 |
| **D3** | **放大末步取整** | `ceil(fontsize * rate)`，**在最终字号上 ceil**（PC:239） | `round(15*rate)` 得基准字号，宿主再 `base * (fontsize/15)` **不再取整**（`danmaku_merge.rs:684`、`video.rs:1439/1453`） | **简化** | 若追 pakku 观感：`ceil` 放到宿主算完最终像素后 |
| **D4** | **默认 `cross_mode`** | **`true`**（CF:24）——滚动/顶部/底部/高级可互相合并 | **`false`**（`danmaku_merge.rs:119`）——按 mode 分桶 | **参数不同** | 若要"原样"，默认改 true；注意这会与 `MODE_ELEVATION`（D5）联动 |
| **D5** | **mode 提升** | `MODE_ELEVATION=true`：簇内有 mode 4 则代表变 4，否则有 5 则变 5（PC:219-230） | **完全没有**（`Merged` 只带 `item.mode`，宿主直接用 `m.item.mode`，`video.rs:1452`） | **缺失** | `Cluster::finish` 计算 `max_mode`；`Merged` 加 `mode` 覆盖 |
| **D6** | **字号聚合规则** | `max_dm_size` 从**代表位置**的 fontsize 起算，只被 `fontsize<30` 的 peer 抬高（PC:210-217, 232） | 直接用代表位置那条的 `fontsize`（`danmaku_merge.rs:800` `self.members[idx].clone()`） | **缺失** | 同上，在 `finish` 里加聚合 |
| **D7** | **距离级长度快筛** | `abs(len_p - len_q) <= max_dist` → **`<=`**（W:204） | `abs(la-lb) > threshold` → 否，**`>`**（`danmaku_merge.rs:592`），其中 threshold 是**折算后**的值 | **简化** | pakku 快筛用**未折算**的 `max_dist`；bili-rs 用折算值 → 短句上 bili-rs **更严**（`max_dist=5`、`len_sum=3` 时 pakku 快筛容差 5，bili-rs 容差 1） |
| **D8** | **距离级阈值折算** | `edit_dis < max_dist * len_sum / min_danmu_size`，**整数除法向下取整**（W:208-210） | `floor((max_dist*len_sum - 1)/min_size)`，等价改写（`danmaku_merge.rs:557-561`） | **等价** ✓ | 无需动作（两者对同一输入给出同一结果） |
| **D9** | **拼音快筛阈值** | `abs(len_p-len_q) <= max_dist`（W:218） | `abs(pinyin_len差) <= max_distance`（`danmaku_merge.rs:603-604`） | **等价** ✓ | 无需动作 |
| **D10** | **拼音词典** | `pinyin_dict.txt` 6763 行，`{codepoint, {primary_id, secondary_id}}`，**60 个 id**（0..59，最大组 545 字）（`repo-cpp/src/pinyin_dict.txt`） | `pinyin` crate 的无声调全拼（`danmaku_merge.rs:383-398`） | **有意差异**（已声明，`danmaku_merge.rs:34-43`） | 若要"严格原样"需替换词典；**不建议**——crate 粒度更细且不易误合并 |
| **D11** | **跨分片去重** | `ids_included_in_prev` + `max_included_time`，**依赖 `DanmuObject.id`**（PC:158-188） | 完全没有；`danmaku_build` 把全片一次喂给 `merge`（`video.rs:1361`） | **缺失（但机制上不需要）** | bili-rs 一次拿全片，**天然无分片边界**。仅当将来改分段加载才需要 |
| **D12** | **next-chunk 前瞻 + `index_r_lock`** | 聚类前瞻下一分片前缀；`begin_index_lock()` 后只许并入不许开新簇（CS:294-314；W:263-265, 300-303） | 无（同 D11） | **缺失（不需要）** | 同上 |
| **D13** | **黑名单** | `BLACKLIST` 机制在（CS:82-98, 222-237），但 DEFAULT_CONFIG 已 `delete`（CF:137）→ 现代版本恒空 | 无 | **等价**（默认都无效果） | 若要恢复需同时恢复设置页 |
| **D14** | **白名单** | `WHITELIST` 命中 → 不合并、单独输出、`desc='命中白名单'`（CS:73-80, 238-244）；默认空 | 无 | **缺失（默认无效果）** | 低优先 |
| **D15** | **FORCELIST 改写 + `APPLY_SINGULAR`** | 默认 `^23{2,}$→23333`、`^6{3,}$→66666`（CF:20-21）+ 默认**不回写** `content`（CF:22） | 引擎里有 `regularize_repeats`（`danmaku_merge.rs:278-287`），**且改的是 `normalized`**，展示仍用原文（`danmaku_merge.rs:822-824`） | **等价** ✓（语义与默认一致） | 若要暴露 FORCELIST 则需加"任意 pattern→repl 列表"字段 |
| **D16** | **密度后处理（缩小/丢弃/转滚动）** | `SHRINK_THRESHOLD`/`DROP_THRESHOLD`/`SCROLL_THRESHOLD`/`dispval`/`judge_drop`/权重分布（PC:17-19, 87-138, 256-393） | 完全没有 | **缺失（默认全部关闭）** | **默认行为下不必要**；要"全部能力"则是一个独立子系统（含随机数） |
| **D17** | **`proto_animation` 清理** | `DANMU_MARK!=='off' && cnt>MARK_THRESHOLD` ⇒ `extra.proto_animation=''`（PC:246-250） | `Danmaku` 结构里没有 `extra`（`danmaku_merge.rs:60-68`） | **缺失** | B 站 proto 有 `animation` 字段时需要 |
| **D18** | **彩色弹幕热清** | `proto_attr & 4` ⇒ `proto_colorful=0`（PC:378-380） | 无 | **缺失** | 低优先（依赖 proto_attr） |
| **D19** | **`weight` / `proto_likecount` 聚合** | 权重取簇内 max、`likecount` 取簇内和（PC:214-235）；XML 入口把 weight 硬编成 10（`interface_xml.ts:46`） | `Danmaku` 无 weight/likecount 字段 | **缺失（XML 源下无意义）** | 仅在做 `DROP_THRESHOLD` 时需要（见 D16） |
| **D20** | **用户脚本钩子** | `pakku_before` / `pakku_after` / `proto_view` / `welldone`（SC:252-265, 402-415, 443-484） | 无 | **缺失（扩展点）** | 与弹幕合并无强关联；Rust 侧若要做需设计 trait |
| **D21** | **统计维度** | `Stats` 23 个字段（`types.ts:112-192`），含按 reason 分项的合并计数、`deleted_blacklist_each`、`num_max_combo`、`num_max_dispval` | `DanmakuMergeStats{before, after, merged_in, max_count, elapsed_ms, enabled, params}`（`video.rs:1210-1228`） | **简化** | 补"按 `Matches` 分项计数"即够（引擎已返回 `Matches` 枚举，只是没往外报） |
| **D22** | **`disp_str` 展示串** | 单独维护 `pakku.disp_str`（= `trim_dispstr(content)`），用于 `dispval` 与 tooltip 匹配（PC:114-119；`panel.ts:272-278`） | 无（只有 `content`） | **缺失** | 仅在实现 D16/tooltip 时需要 |
| **D23** | **`select_median_length` 并列取法** | 按 `length` 升序取 `sorted[⌊n/2⌋]`，并列依赖 sort 稳定性 → **不确定**（CS:111-118） | 按 `chars().count()` 升序取 `cands[len/2]`（`danmaku_merge.rs:814-825`） | **等价**（实现同形） | 可选：改成显式确定性规则 |
| **D24** | **`best_norm` 并列取法** | `most_texts` 保序、由 `select_median_length` 决定（CS:152-167） | `max_by(count, 然后**字典序最小**)`（`danmaku_merge.rs:808-811`） | **等价**（bili-rs 更确定） | 无需动作 |
| **D25** | **默认时间窗** | `THRESHOLD = 30` 秒（CF:11） | `window_ms = 20_000`（`danmaku_merge.rs:115`，照 PiliNara） | **参数不同** | 若要原样：默认改 30000；设置页域从 `[5,40]s` 扩到 `[-1,180]s`（`prefs/danmaku.rs:206`） |
| **D26** | **"完全相同的文本"判定** | `p.orig == q.orig` —— **原始** UTF-16 数组（W:198），所以 `哈哈哈` 与 `哈哈哈。` **不算 identical**（要靠距离级） | `a.normalized == b.normalized`（`danmaku_merge.rs:586`）→ 归一化后相同即 `Exact` | **简化**（bili-rs 把 identical 提前到归一化后） | 观察差异：pakku 会把 `哈哈哈。`/`哈哈哈` 记成 `≤1`，bili-rs 记成 `==`。**建议保留 bili-rs 行为**（展示原因更准） |
| **D27** | **`orig` 长度用 UTF-16 单元** | `len_sum = p.orig.size() + q.orig.size()`（W:193）与 `inp.length`（CS:36）都是 UTF-16 单元数；emoji 算 2 | `chars().count()`，emoji 算 1（`danmaku_merge.rs:340`） | **简化** | 含 emoji/生僻字的弹幕上阈值折算会不同。若要严格对齐需按 `.encode_utf16().count()` |
| **D28** | **`MAX_STRING_LEN=16005` 截断** | 超长文本被 WASM ABI 截断（SB:8） | Rust `String` 无上限 | **有意差异** ✓ | 无需动作 |
| **D29** | **`use_pinyin` 默认** | `TRIM_PINYIN = true`（CF:14） | `use_pinyin = true`（`danmaku_merge.rs:120`） | **等价** ✓ | 无需动作 |
| **D30** | **`max_cosine` 默认与关闭语义** | `45`；`>100` 关闭该级（CF:13；W:232） | `45`；`>100` 关闭（`danmaku_merge.rs:617`） | **等价** ✓ | 无需动作 |
| **D31** | **`max_dist` 默认** | `5`（CF:12） | `5`（`danmaku_merge.rs:116`） | **等价** ✓ | 无需动作 |
| **D32** | **`REPRESENTATIVE_PERCENT`** | `20`，`floor(n*20/100)` clamp（PC:192-194） | `20`，`floor(n*20/100)` clamp（`danmaku_merge.rs:798-799`） | **等价** ✓ | 无需动作 |
| **D33** | **`mode 8/9` 无条件跳过** | 是（CS:205-218） | 是（`danmaku_merge.rs:641-643`） | **等价** ✓ | 无需动作 |
| **D34** | **`pool 1` 默认跳过** | `PROC_POOL1=false` → 跳过（CF:27） | `skip_subtitle=true` → 跳过（`danmaku_merge.rs:644`） | **等价** ✓ | 无需动作 |
| **D35** | **`mode 7` 默认处理** | `PROC_TYPE7=true` → **参与合并**（CF:25） | `skip_advanced=true` → **不参与**（`danmaku_merge.rs:638`） | **参数不同** ⚠️ | pakku 的 mode 7 参与；若要原样需 `skip_advanced=false`。但 mode 7 常是脚本定位弹幕，**保守起见建议保留 bili-rs 默认**并记录为有意差异 |
| **D36** | **`mode 4` 默认处理** | `PROC_TYPE4=true` → 参与（CF:26） | `skip_bottom=false` → 参与（`danmaku_merge.rs:647`） | **等价** ✓ | 无需动作 |
| **D37** | **`index_l` 上界 / 索引夹取** | `MAX_IDX_RANGE=(1<<19)-3`，超界左移（W:180, 276-277） | 无（`flush_expired` 直接 remove） | **等价**（实现不同，语义同） | 无需动作 |
| **D38** | **`precise_matcher` 哈希快路径** | 有；且命中后**强制改写 reason 为 identical**（W:280-289） | 无 | **缺失（性能优化）** | 纯优化；bili-rs 的 `MergeParams::matches` 先比 normalized 已覆盖大半 |

---

## 3. 可执行的 Rust 落地方案

### 3.1 增量 vs 重写（明确结论）

| 能力 | 结论 | 理由 |
|---|---|---|
| 归一化（A.1-A.4） | **增量**：`normalize` 已正确；**新增** `EnhanceRule`（FORCELIST 列表）+ `normalize_with_rules(text, &rules) -> (bool, String)` | `danmaku_merge.rs:201-216` 的流水线结构可直接扩展；但 `FORCELIST` 是**任意正则**，纯 Rust 需 `regex` crate（**注意**：`regex` 不支持 lookahead，`TRIM_CJK_SPACE_RE` 的 `(?=…)` 得手写成 bili-rs 现在的 `remove_cjk_inner_spaces`，已做 ✓） |
| 预筛（A.5） | **增量**：`is_mergeable` 扩展为返回三态 `Skip(单独输出) / Delete(丢弃) / Merge(参与)` | 现在只返回 `bool`（`danmaku_merge.rs:637-651`）；需要区分"独立输出"与"丢弃" |
| 相似度 4 级（B） | **增量 + 3 处修正**：① identical 语义（D26 建议保留现状）；② 长度快筛改用**未折算**阈值（D7）；③ 长度改 `encode_utf16().count()`（D27，可选） | `matches` 的**级别顺序**（`danmaku_merge.rs:585-624`）与 pakku 完全一致 ✓ |
| 时间窗聚类（C） | **增量的 80%**：簇机制已等价（D32 等）；**新增** `chosen_str` 的 `desc`（"采用了出现 N 次的文本"）与 `sim_reason` 记录 | `Cluster`（`danmaku_merge.rs:758-770`）已有 `root`/`members`/`first_progress`；只差"每 peer 的 reason"字段 |
| 跨分片去重（D）/ 前瞻（D11-D12） | **不需要**（全片一次合并） | `video.rs:1361` 的调用方式天然规避 |
| mode 提升 + 字号聚合（E2） | **增量**：`Cluster::finish` 加两个小循环 | 约 20 行 |
| 条数标记（E3） | **需要改约定**（引擎/宿主边界） | 见 §3.3 |
| 放大（E4） | **增量**：`fontsize_for` 改公式 + 默认值；**新增** `ceil` 选项 | 约 15 行 |
| 密度后处理（E5） | **新模块**（`danmaku_density.rs`），不放进 `danmaku_merge.rs` | 与合并正交，且含随机数（需显式注入 RNG） |
| 黑/白名单（D13-D14） | **新字段 + 小函数** | 需 `regex` crate |

**结论：`danmaku_merge.rs` 的主人应该做增量改造，不需要重写。** 现有结构（`Prepared` / `Cluster` / `MergeParams` / `Matches`）没有阻塞性设计缺陷；缺口集中在**输出侧（标记/放大/mode）**和**可选的后处理子系统**。

### 3.2 参数结构体（建议的最终形态）

```rust
/// 条数标记的位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MarkPosition {
    #[default]
    Prefix,   // pakku 默认 'prefix'
    Suffix,
    Off,
}

/// 条数标记的写法。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MarkStyle {
    #[default]
    Subscript,   // ₍₅₎    —— pakku DANMU_SUBSCRIPT=true
    Bracket,     // [x5]   —— DANMU_SUBSCRIPT=false
}

/// 预筛动作：pakku 区分"独立输出"（保留）与"删除"（丢弃）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prescreen {
    /// 参与合并
    Merge,
    /// 不合并，但**原样输出**（字幕/mode7/mode4 开关关闭时、白名单命中）
    PassThrough,
    /// **丢弃**（黑名单命中）—— 不输出，但记入 `deleted`
    Delete,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MergeParams {
    // ---- 已有 ----
    pub window_ms: i64,                 // pakku: THRESHOLD*1000  默认 30_000
    pub max_distance: i32,              // pakku: MAX_DIST        默认 5
    pub max_cosine: i32,                // pakku: MAX_COSINE      默认 45（>100 = 关）
    pub representative_percent: u32,    // pakku: REPRESENTATIVE_PERCENT  默认 20
    pub cross_mode: bool,               // pakku: CROSS_MODE      默认 true  ← D4
    pub use_pinyin: bool,               // pakku: TRIM_PINYIN     默认 true
    pub skip_subtitle: bool,            // pakku: !PROC_POOL1     默认 true
    pub skip_advanced: bool,            // pakku: !PROC_TYPE7     默认 false ← D35
    pub skip_bottom: bool,              // pakku: !PROC_TYPE4     默认 false
    pub enlarge: bool,                  // pakku: ENLARGE         默认 true
    pub mark_threshold: u32,            // pakku: MARK_THRESHOLD  默认 1
    // ---- 新增 ----
    /// 放大门槛：`count <= enlarge_min_count` 时 rate=1.0。pakku 等价于 **5**。
    /// 保留为参数（bili-rs 自有的可调项），默认改 5。
    pub enlarge_min_count: u32,
    /// 放大对数底。pakku 写死 **5.0**。
    pub enlarge_log_base: f64,
    /// 是否对最终字号 `ceil`（pakku 是；bili-rs 现在不是）—— D3
    pub enlarge_ceil: bool,
    /// 条数标记位置/写法 —— D1
    pub mark_position: MarkPosition,
    pub mark_style: MarkStyle,
    /// 合并后尽量提升为固定弹幕（mode 4/5）—— D5
    pub mode_elevation: bool,
    /// 归一化增强规则（FORCELIST）：`(pattern, replacement)`，按序试，命中即替换 —— A.4
    pub enhance_rules: Vec<(String, String)>,
    /// 命中增强规则后是否继续试后续规则（pakku FORCELIST_CONTINUE_ON_MATCH=true）
    pub enhance_continue_on_match: bool,
    /// 是否把增强规则的改写结果写回展示文本（pakku APPLY_SINGULAR=false）
    pub enhance_apply_to_content: bool,
    /// 白名单（正则源串）。命中 → `Prescreen::PassThrough`
    pub whitelist: Vec<String>,
    /// 黑名单：`(is_regex, pattern)`。命中 → `Prescreen::Delete`
    pub blacklist: Vec<(bool, String)>,
}
```
> 命名建议：把 `enlarge_threshold` 改名为 `enlarge_min_count`，语义从"严格大于"改成"`<=` 就不放大"
> ——避免与 `mark_threshold`（严格大于）混淆。**这一改名是破坏性的，需与调用方同步**
> （`prefs/danmaku.rs:126/138/152/167-169/198/213/217-223`、`ui/page/settings.rs:732-740`、`api/video.rs:325`）。

### 3.3 函数签名（建议）

```rust
// ---------- 归一化 ----------
/// 点 1：按 FORCELIST 逐条改写，返回 (是否命中过, 改写后文本)。
/// 与 `normalize` **分离**：FORCELIST 改的是"用于比较的 str"，不参与宽度折叠的顺序。
pub fn apply_enhance_rules(text: &str, p: &MergeParams) -> (bool, String);

/// 点 2：完整归一化（保持现有签名，内部不再处理 FORCELIST）。
pub fn normalize(text: &str) -> String;

// ---------- 相似度（保持现有签名，只调整内部阈值口径） ----------
impl MergeParams {
    /// **修正 D7**：长度快筛用 pakku 的 `<= max_distance`（未折算）。
    pub fn length_prefilter_passes(&self, len_a: usize, len_b: usize) -> bool;
    pub fn max_distance_for(&self, len_a: usize, len_b: usize) -> i32;  // 保持不变
    pub fn matches(&self, a: &Prepared, b: &Prepared) -> Matches;        // 保持不变
}

// ---------- 聚类 ----------
/// 每个 peer 带上命中原因（用于 desc / 诊断 / 统计）—— D21
#[derive(Debug, Clone, PartialEq)]
pub struct Peer {
    pub item: Danmaku,
    pub reason: Matches,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Merged {
    pub item: Danmaku,
    pub count: u32,
    pub fontsize: f64,
    /// **新增**：是否要标条数（由 `count > mark_threshold` 决定）
    pub show_count: bool,
    /// **新增**：簇内提升后的 mode（`mode_elevation` 关闭时 = `item.mode`）—— D5
    pub mode: i32,
    /// **新增**：诊断说明（照 pakku `desc`）—— 例如
    /// `["采用了出现 12 次的文本", "已放大 1.43 倍：合并数量为 10"]`
    pub desc: Vec<String>,
    /// **新增**：预筛动作（`Delete` 的条目**不输出**，只进 `deleted`）
    pub prescreen: Prescreen,
}

/// 簇的产出（含丢弃项）
pub struct MergeOutput {
    pub items: Vec<Merged>,
    /// 被黑名单删除的条目（对应 pakku `deleted_chunk`）
    pub deleted: Vec<(Danmaku, String)>,
    /// 按 `Matches` 分项的合并计数 —— D21
    pub stats: MergeCounters,
}

pub fn merge(items: &[Danmaku], params: &MergeParams) -> MergeOutput;   // 改签名
```

```rust
// ---------- 条数标记（宿主层，`api/video.rs`）---------- D1
/// pakku `to_subscript` + `make_cnt` 的 Rust 版。
pub fn count_mark(count: u32, style: MarkStyle) -> String {
    match style {
        MarkStyle::Subscript => {
            let digits: String = count.to_string()
                .chars()
                .map(|c| char::from_u32(0x2080 + (c as u32 - '0' as u32)).unwrap_or(c))
                .collect();
            format!("₍{digits}₎")
        }
        MarkStyle::Bracket => format!("[x{count}]"),
    }
}

/// 把标记贴到文本上（`Off` 或 `count <= threshold` 时原样返回）。
pub fn apply_count_mark(text: &str, count: u32, p: &MergeParams) -> String {
    if p.mark_position == MarkPosition::Off || count <= p.mark_threshold {
        return text.to_string();
    }
    let mark = count_mark(count, p.mark_style);
    match p.mark_position {
        MarkPosition::Prefix => format!("{mark}{text}"),
        MarkPosition::Suffix => format!("{text}{mark}"),
        MarkPosition::Off => text.to_string(),
    }
}

// ---------- 放大（引擎层，`danmaku_merge.rs`）---------- D2/D3
impl MergeParams {
    /// pakku `calc_enlarge_rate`。`count <= enlarge_min_count` → 1.0。
    pub fn enlarge_rate(&self, count: u32) -> f64 {
        if !self.enlarge || (count as u64) <= self.enlarge_min_count as u64 || self.enlarge_log_base <= 1.0 {
            return 1.0;
        }
        (count as f64).ln() / self.enlarge_log_base.ln()
    }
    /// 基准字号 × rate（`enlarge_ceil` 时 ceil 到整数）。
    pub fn fontsize_for(&self, count: u32) -> f64 {
        let v = BASE_FONTSIZE * self.enlarge_rate(count).max(1.0);
        if self.enlarge_ceil { v.ceil() } else { v.round() }
    }
}
```
> ⚠️ **`fontsize_for` 的返回值必须保持"单调不减且 ≥ 基准"**（`danmaku_merge.rs:670-678` 的不变量，
> 宿主 `video.rs:1439` 依赖它）。`ceil` 与 `max(1.0)` 都不破坏该不变量。

```rust
// ---------- 宿主换算（`api/video.rs::merged_to_item`）---------- D1/D3
fn merged_to_item(m: &Merged, p: &MergeParams) -> DanmakuItem {
    let text = apply_count_mark(&m.item.content, m.count, p);
    let scale = (m.fontsize / BASE_FONTSIZE).max(1.0);
    let base = if m.item.fontsize > 0 { m.item.fontsize as f64 } else { 25.0 };
    // D3：要严格对齐 pakku 就 `ceil`；要平滑就保持不取整（推荐保持不取整）
    let final_size = if p.enlarge_ceil { (base * scale).ceil() } else { base * scale };
    DanmakuItem {
        text,
        mode: DanmakuMode::from_bilibili_mode(m.mode.max(0) as u32),   // D5
        font_size: final_size as f32,
        ..raw_to_item(&m.item)
    }
}
```

### 3.4 关键阈值的**确切数值**（一表速查）

```text
min_danmu_size          = max(1, max_distance * 2)            默认 10
距离级：len_sum >= 10  →  dist <= 5
        len_sum <  10  →  dist <  5*len_sum/10  （整数除法/floor）
                          len_sum=9 → dist < 4  → <= 3
                          len_sum=8 → dist < 4  → <= 3
                          len_sum=6 → dist < 3  → <= 2
                          len_sum=4 → dist < 2  → <= 1
                          len_sum=2 → dist < 1  → <= 0
拼音级：同上折算，长度取 pinyin token 数
余弦级：100*x*x/(y*z) >= 45     （整数，截断）
        守卫 dist >= len_sum 时跳过
时间窗：簇首 time_ms 与当前条目 time_ms 之差 <= 30_000ms 才合并
放大  ：count <= 5 → 1.0；否则 ln(count)/ln(5)
        ceil(源字号 * rate)   ← pakku；bili-rs 现在是 round(15*rate) 后乘倍率不取整
条数  ：count > 1 → 前缀 ₍₍下标数字₎₎，例如 ₍₅₎哈哈哈哈
```

---

## 4. 需要补的单测清单

### 4.1 归一化

| # | 用例 | 期望 | 依据 |
|---|---|---|---|
| N1 | `normalize("啊啊啊。！?")` | `"啊啊啊"` | CS:39-44（已有测试 `danmaku_merge.rs:1022` ✓） |
| N2 | `normalize("。。。")` | **非空**（回退全长） | CS:42-43（已有 ✓） |
| N3 | `normalize("2333")` → `"2333"` 经 **FORCELIST** → `"23333"` | 增强规则命中；`content` **不变** | CF:20-22、CS:248-256 |
| N4 | `normalize("2333;")` | **不**折叠成 23333 | `;`→`；` 逆向映射（CS:18），`；`∉ENDING |
| N5 | `normalize("你好:")` | `"你好："`（全角冒号保留） | `U+FF1A` 缺口 + `:`→`：` 逆向 |
| N6 | `normalize("你 好 吗")` | `"你好吗"` | CS:56 一次 replaceAll 内连续删除 |
| N7 | `normalize("a b")` | `"a b"`（`a` 不在左字符类） | CS:14 |
| N8 | `enhance_rules_continue_on_match`：两条规则都命中时 | `CONTINUE=true` 两条都替换；`false` 只第一条 | CS:64-65 |
| N9 | `enhance_apply_to_content=false` 时 | 聚类用改写文本，**展示用原文** | CF:22、CS:248-256 |

### 4.2 相似度

| # | 用例 | 期望 | 依据 |
|---|---|---|---|
| S1 | `哈哈哈。` vs `哈哈哈` | pakku = `Distance(1)`（**不是** identical）；bili-rs = `Exact` | W:198-199 vs `danmaku_merge.rs:586`（**选一个并测它**） |
| S2 | 同音不同字：`耗子尾汁` vs `好自为之` | `Matches::Pinyin` | 已有测试 `danmaku_merge.rs:1102-1125` ✓ |
| S3 | **短句距离级**：`len_sum=3`、`max_dist=5` | `edit_dis < 1` → 只有 dist=0 才合并（`对` vs `对呀` 靠快筛+折算=1 命中；`对` vs `好` 不命中） | W:204-210 |
| S4 | **长度快筛口径（D7）**：`max_distance=5`，两条长度差 = 3 | pakku 快筛**通过**（3 ≤ 5）；bili-rs 现在**被否**（3 > 折算阈值 1） | W:204 vs `danmaku_merge.rs:592` |
| S5 | 无公共字符守卫：`前方高能预警` vs `完全无关内容` | `Matches::No`，且**不调用** `gram_cosine` | W:232-235（已有测试 ✓） |
| S6 | `max_cosine=101` | 余弦级关闭（`gram` 也不构建） | W:112 |
| S7 | **余弦公式等价**：取 `x=63` 附近一组，比对 `100*x*x/(y*z)` 与 `(float)x*x/y/z` | 整数结果一致（±1 之内） | W:170 |
| S8 | **换序距离 0**：`AB` vs `BA` | 距离 0（bag distance 故意如此） | W:126-145 |
| S9 | 单字符文本 | `gram` 非空（首尾环绕，1 个 gram） | W:112-120 |
| S10 | `cross_mode=false` 时不同 mode | 直接否（**连 identical 都不看**） | W:187-188 |
| S11 | 含 emoji 文本（D27） | 若按 pakku 需 `encode_utf16().count()`；按现状 `chars().count()` | W:193 |

### 4.3 聚类

| # | 用例 | 期望 | 依据 |
|---|---|---|---|
| C1 | 同一波 2 条、窗口内 | 合成 1 条，`count=2` | 已有 ✓ |
| C2 | **窗口边界**：差值 == `window_ms` | **合并**（`<=`） | CS:278 |
| C3 | 超出窗口 | 不合并 | 已有 ✓ |
| C4 | 新增：**窗口基准是簇首**，不是上一条 | 3 条：t=0、t=25s、t=50s（窗 30s）→ 第 2 条并入（25≤30），第 3 条**另开簇**（50>30） | CS:276-282 |
| C5 | 簇首不更换 | 第 4 条只与簇首比 | CS:284-288 |
| C6 | `cross_mode=true`（pakku 默认）时滚动+顶部能合并 | 1 条 | CF:24 |
| C7 | **mode 提升**：滚动 + 底部合并 | 结果 mode = **4** | PC:219-230 |
| C8 | 滚动 + 顶部（无底部） | 结果 mode = **5** | 同上 |
| C9 | **字号聚合**：代表位置 fontsize=25，簇内有 28 与 **35** | `max_dm_size = 28`（**35 被排除**，因 `>=30`） | PC:216-217 |
| C10 | `weight`/`likecount` 聚合 | max / sum | PC:214-235 |
| C11 | 单条簇 | `chosen_str = 原文`，不经中位长度选择 | CS:145-150 |
| C12 | 多条簇 | `chosen_str` = 最高频归一化文本对应的**中位长度原文** | CS:151-173 |
| C13 | 并列最高频 | 结果**确定**（bili-rs 现为字典序最小） | CS:167 vs `danmaku_merge.rs:808-811` |

### 4.4 显示（**新增重点**）

| # | 用例 | 期望 | 依据 |
|---|---|---|---|
| **P1** | **`count=2`、默认参数** | 文本 = **`₍₂₎哈哈哈哈`**（不是 `哈哈哈哈 ×2`） | PC:63/71、CF:30-32 |
| **P2** | **`count=1`** | 文本 = `哈哈哈哈`（**不加标记**：`1 > 1` 假） | PC:69/71 |
| **P3** | `mark_position=Suffix` | `哈哈哈哈₍₂₎` | PC:69 |
| **P4** | `mark_style=Bracket` | `[x2]哈哈哈哈` | PC:65 |
| **P5** | `mark_position=Off` | `哈哈哈哈`（且**不清** `proto_animation`） | PC:58-59、245 |
| **P6** | `count=10`、`mark_style=Subscript` | `₍₁₀₎…`（下标 1 与 0） | PC:46-53 |
| **P7** | `count=120` | `₍₁₂₀₎…` | 同上 |
| **P8** | **门槛内不放大**：`count=3`、默认 | `fontsize == 基准`（25 源字号 → **25**） | PC:14 |
| **P9** | **门槛内照样标条数**：`count=3` | 文本带 `₍₃₎`，但字号不变 | PC:14 vs PC:69（**两个独立开关**） |
| **P10** | **`count=5`** | **不放大**（`count <= 5` → rate 1.0） | PC:14 |
| **P11** | **`count=6`** | rate = `ln6/ln5 ≈ 1.1133`；源 25 → `ceil(27.83) = 28` | PC:13-15, 239 |
| **P12** | **`count=10`** | rate ≈ 1.4307；源 25 → `ceil(35.77) = 36` | 同上 |
| **P13** | **`count=625`** | rate = `ln625/ln5 = 4.0`；源 25 → `100` | 同上 |
| **P14** | **字号单调不减**：`count = 1..=2000` | `fontsize_for` 单调不减且 ≥ 基准 | `danmaku_merge.rs:1402-1408`（保持 ✓） |
| **P15** | `enlarge=false` | 字号 = 基准，**文本仍带标记** | PC:237 |
| **P16** | 白名单命中 | **不参与合并**、单独输出、`desc` 含 `"命中白名单"` | CS:238-244 |
| **P17** | 黑名单命中 | **完全消失**（不入输出），进 `deleted`，原因 `"命中黑名单：…"` | CS:222-237 |
| **P18** | 黑名单字符串项大写输入 | 小写比较命中（`"AB"` 命中小写 pattern） | CS:89-91 |
| **P19** | mode 7 且 `content` 是 JSON 数组 | 只对 `[4]` 元素加标记，重新 `JSON.stringify` | PC:106-115 |
| **P20** | `desc` 文案 | `"已放大 1.43 倍：合并数量为 10"`（`toFixed(2)` = 2 位小数） | PC:241 |

---

## 5. 三个必须先定夺的设计问题

### 5.1 条数标记应该放在哪一层？（最重要）

pakku 的做法是**在 `post_combine` 里就地改 `content`**——因为它的出口就是 `content`（XML/protobuf 的文本字段）。
bili-rs 现在是"引擎给标志、宿主拼字符串"，分离度更高但**格式与 pakku 不同**。

**建议**：保留分离（引擎给 `count`，宿主拼），但把**格式函数放到引擎里**（`count_mark` / `apply_count_mark`，
见 §3.3），宿主只调用。理由：
- 格式是"规格的一部分"（默认 `₍N₎` 是 pakku 的用户可见契约），放在引擎里才能被单测覆盖；
- Erika 的 `DanmakuItem` 没有 `count` 字段（`video.rs:1416-1422` 已说明），所以最终仍必须落到文本上。

### 5.2 `cross_mode` 和 `skip_advanced` 的默认值要不要改成 pakku 的？

| 参数 | pakku | bili-rs | 改的风险 |
|---|---|---|---|
| `cross_mode` | **true** | false | 改 true：滚动与顶部/底部会合并 → 配合 `MODE_ELEVATION` 变成固定弹幕。**观感变化大**（原本"滚过去"的弹幕会贴在顶上） |
| `skip_advanced` | `PROC_TYPE7=true` → 参与 | true → 跳过 | 改 false：mode 7 是脚本定位弹幕，合并后位置信息丢失，可能渲染异常 |

**建议**：`cross_mode` 与 `skip_advanced` **保留 bili-rs 现状**，但把 pakku 的值写进设置页文案（"pakku 默认为跨模式合并"），
让用户在知情下自己选。这是"原样复刻算法"与"不在宿主里引入渲染回归"之间的最小让步。

### 5.3 密度后处理（§1.11）要不要做？

- **默认全部关闭**（`SHRINK_THRESHOLD=0`、`DROP_THRESHOLD=0`）→ **默认行为下不影响"原样复刻"**。
- 它含 `Math.random()`（`post_combine.ts:137`）→ 若要做，**必须**把 RNG 作为参数注入（`&mut impl Rng` 或 `f64` 回调），
  否则无法写确定性单测。
- 它依赖 `weight` / `proto_likecount` / `proto_attr` 这些 **`Danmaku` 结构里没有的字段**（D19）→
  需要先扩数据模型，且 XML 源下 `weight` 恒为 10（`interface_xml.ts:46`）→ **XML 路径下 `judge_drop` 的权重保护项几乎恒为同一值**。

**建议**：**不在本轮做**。列为独立的工作项，等"合并 + 标记 + 放大"这条主线落地并验证观感后再评估。

---

## 6. 摘录的样例 / 测试向量（含来源）

**T1 — 同音不同字（拼音级专有）**：`耗子尾汁` / `好自为之`
来源：`danmaku_merge.rs:1104-1112` 的注释与测试（引擎已有，✓ 保留）。

**T2 — 换序距离 0（bag distance 特性）**：`AB` / `BA` → 距离 0
来源：`main.cpp:126-145` 的注释 `this is NOT the real edit_distance ... actually this takes O(n) time`。

**T3 — pakku 官方截图里的真实标记**：
`pakkujs/page/img/danmu-prefix.png` → `(27)万恶之…` / `(9)波澜哥永不过…` / `(6)波澜每日一…`
（`(N)` 在截图里是下标 `₍N₎` 的渲染结果）。

**T4 — 选项页的格式定义**（可直接作为断言文本）：
`pakkujs/page/options.html:410-411`
```html
<label for="danmu-subscript">数量标记显示成下标：</label>
<span><code class="font-bili-danmu">₍₂₎就像这样</code>，<code class="font-bili-danmu">[x2]而不是这样</code></span>
```

**T5 — 默认 FORCELIST**（可直接作为配置断言）：
`pakkujs/background/config.ts:20-21`
```js
FORCELIST: [["^23{2,}$", "23333"], ["^6{3,}$", "66666"]],
```

**T6 — 放大门槛的用户文档**：
`pakkujs/page/options.html:415-416`
```html
<label for="enlarge">弹幕合并后增大字号：</label>
<span>超过 5 条弹幕被合并后字号将相应变大，避免内容被忽略</span>
```

**T7 — 拼音词典形状（6763 行 / 60 个 id）**：
`pakkujs/similarity/repo-cpp/src/pinyin_dict.txt`
```
{0x554a, {1, 0}},     // 啊 → id 1，无次读音
{0x57c3, {2, 0}},     // 埃 → id 2
```
（`repo-cpp/src/pinyin_dict.cpp:6-8` 用 `#include` 把这个 txt 直接塞进 map 初始化式。）

**T8 — 距离级阈值折算的整数除法证据**：`main.cpp:208-210`
```cpp
(len_sum < config.min_danmu_size) ?
    edit_dis < config.max_dist * len_sum / config.min_danmu_size :   // 整数除法
    edit_dis <= config.max_dist
```

---

## 7. 交叉引用

- `docs/research/pilinara-danmaku-merge-spec.md` — PiliNara（中间层）的移植规格。**本文与之冲突时以本文为准**
  （pakku 是原始实现）；两者一致的部分集中在归一化流水线（PiliNara N:135-168 与本文 A.3 逐步对应）。
- `src/core/danmaku_merge.rs:34-43` — 引擎自述的"与 pakku 的已知差异"（拼音词典、编辑距离近似、短句阈值折算）。
  本文 §2 的 D1-D6、D8-D10 对它做了补全与校正。
- `src/api/video.rs:1411-1430` — 宿主侧对"为什么条数只能落到文本上"的说明（Erika 无 `count` 字段）。
- `src/prefs/danmaku.rs` — 设置模型与 UI 域；本文 §3.3 的改名会影响此文件多处。
