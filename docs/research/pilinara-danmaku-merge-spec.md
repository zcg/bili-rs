# PiliNara 弹幕合并引擎 — 移植规格（只读分析 + Dart 实测校验）

来源：`D:\Projects\PiliNara` @ `6b06266c18af710993325f08e0790c4011179700`。
文件简写：N=normalizer.dart, S=similarity_matcher.dart, C=clusterer.dart, M=models.dart, P=pinyin_encoder.dart, W=worker_models.dart（均在 `lib/utils/danmaku_merge/`）。
全部只读，未修改 PiliNara 任何文件。标注 **[实测]** 的结论由 `dart run` 对 `lib/utils/danmaku_merge/normalizer.dart` 的逐字复制版直接验证；**[推测]** 为推断。

---

## 0. 配置默认值（移植必需，来自调用方）

`lib/utils/storage_pref.dart:741-771`：`mergeDanmaku=false`、`mergeDanmakuWindowSeconds=20`、`mergeDanmakuMaxDistance=5`、`mergeDanmakuMaxCosine=45`、`mergeDanmakuRepresentativePercent=20`、`mergeDanmakuUsePinyin=true`、`mergeDanmakuCrossMode=false`、`mergeDanmakuSkipSubtitle=true`、`mergeDanmakuSkipAdvanced=true`、`mergeDanmakuSkipBottom=false`。

- `windowMs = mergeDanmakuWindowSeconds * 1000`（`lib/pages/danmaku/controller.dart:74`）→ **默认 20000**。
- 预设（`lib/pages/setting/pages/danmaku_merge_setting.dart:15-27`）：maxDistance ∈ {0 禁用,3,5,8}；maxCosine ∈ {101 禁用,60,45,30}。
- 段长 6 分钟：`controller.dart:61` `segmentLength = 60 * 6 * 1000`。
- `DanmakuMergeConfig` 10 个字段（M:13-37）；W:44-72 给出其序列化键名（`windowMs/maxDistance/maxCosine/representativePercent/usePinyin/crossMode/skipSubtitle/skipAdvanced/skipBottom`），可直接作为 Rust 配置字段名。

---

## 1. normalizer.dart — 归一化流水线

### 可直接实现的事实

**流水线顺序（N:135-168，严格 6 步）**

| 步 | 行 | 操作 | 输入 → 输出 |
|---|---|---|---|
| 0 | N:138 | `replaceAll(RegExp(r'[\r\n\t]'), '')` 后 `.trim()` | 原串 → 删除 CR/LF/TAB + 去首尾空白 |
| 1 | N:139-141 | 空 → **立即 return `""`** | 后续步骤全部跳过 |
| 2 | N:143-149 | 从尾部剥 `_endingChars`，得 `end` | 用**原始** UTF-16 单元查集合 |
| 3 | N:151-157 | 对 `[0,end)` 做宽度折叠（`_widthTable`，未命中保留） | **先剥尾后折宽** |
| 4 | N:158 | `[ \u3000]+` → 单个半角空格 | |
| 5 | N:159 | `_cjkSpaceRe` 删除 CJK 之间的一个空格 | |
| 6 | N:161-167 | `^23{2,}$`→`'23333'`；`^6{3,}$`→`'66666'` | 整串匹配才替换 |

**尾部标点完整符号集（22 个，N:5-28，逐字）**
`.` `。` `,` `，` `/` `?` `？` `!` `！` `…` `~` `～` `@` `^` `、` `+` `=` `-` `_` `♂`(U+2642) `♀`(U+2649) ` `(U+0020)

不含：`;` `:` `：` `；` `"` `'` `#` `$` `%` `&` `*` `(` `)` `[` `]` `{` `}` `|` `\` `` ` `` `<` `>` `\u3000`。注意 `、`(U+3001) 在集合内，但 `：`(U+FF1A)、`；`(U+FF1B) **不在**。

**全角→半角映射表：条目数 = 95，唯一键 = 95，无重复键** **[实测]**
- `_widthTable` 位于 N:37-133，`static final`（不是 `const`）。**[实测]** 用 Dart 逐行状态机解析（处理 `'`/`"` 混用，`unparsed=0`）→ **95 条 / 95 键**。
- 构成：**89 个** U+FF01–U+FF5E 全角 ASCII + `U+3000`(`　`→空格) + **5 个** ASCII→全角逆向条目。
- **恰好缺 5 个槽位**：`U+FF01 ！`、`U+FF0C ，`、`U+FF1A ：`、`U+FF1B ；`、`U+FF1F ？`（U+FF2C Ｌ 存在）。
- **[实测]** 逆向条目共 **5** 条（ASCII 键 → 全角值）：`!`→`！`(N:49)、`;`→`；`(N:67)、`:`→`：`(N:69)、`,`→`，`(N:71)、`?`→`？`(N:76)。
- 其余映射规则 = 全角 ASCII(U+FF01–U+FF5E) → 半角 ASCII(U+0021–U+007E)，即**减 0xFEE0**。
- Rust 等价写法（两种都行）：硬编码 95 条（更稳）；或 `if (0xFF01..=0xFF5E).contains(&c) && !matches!(c, '\u{FF01}'|'\u{FF0C}'|'\u{FF1A}'|'\u{FF1B}'|'\u{FF1F}') { c - 0xFEE0 }` + `U+3000 → ' '` + 5 条逆向映射（**必须记得排除那 5 个槽位**）。
- **逆向条目的可观察影响 [实测]**（最易移植错处）：
  - `你好,` → `你好`（`,` 已被步 2 剥掉，逆向映射从不生效）；`你好;` → **`你好；`**（`;` 不在剥尾集 → 步 3 折成全角 `；`，全角 `；` 也不在剥尾集 → **最终保留全角分号**）
  - 同理 `你好:` → `你好：`；`2333;` → `2333；`（**因此不触发 233 规整**，整串不再匹配 `^23{2,}$`）；`你好；` → `你好；`（输入已全角，同样不剥）
  - `2333，` → `23333`（尾 `，` 在剥尾集 → 先剥成 `2333` → 步 6 命中）；`2333：` → `2333：`（不命中）

**规整化正则完整清单（仅 2 条）**

```dart
N:34:  static final RegExp _repeat233Re = RegExp(r'^23{2,}$', caseSensitive: false);
N:35:  static final RegExp _repeat666Re = RegExp(r'^6{3,}$', caseSensitive: false);
N:161-166:  if (_repeat233Re.hasMatch(text)) return '23333';
            if (_repeat666Re.hasMatch(text)) return '66666';
```
- `^23{2,}$` = 整串 = `2` + ≥2 个 `3`（≥3 字符）→ 固定返回 `"23333"`（**非**长度保持）。`"233"` 不匹配。`"23333"` 幂等。
- `^6{3,}$` = 整串为 ≥3 个 `6` → 固定 `"66666"`。**[实测]** `666`→`66666`。
- `caseSensitive:false` 对纯数字无影响。
- **[实测]** Dart `$` 在默认（非 multiLine）下等价于字符串末尾：`RegExp(r'^6{3,}$').hasMatch('666\n')` = **false**。所以 Rust 用 `\A..\z` 或手写判断均可，无差异。
- Rust 建议手写：`s.len()>=3 && s.starts_with('2') && s[1..].chars().all(|c| c=='3')`、`s.len()>=3 && s.chars().all(|c| c=='6')`（字节比较对 ASCII 安全）。

**其他正则**

```dart
N:30:   RegExp(r'[ \u3000]+');
N:31-33: RegExp(r'([\u3000-\u9FFF\uFF00-\uFFEF]) (?=[\u3000-\u9FFF\uFF00-\uFFEF])');
N:159:  replaceAllMapped(_cjkSpaceRe, (match) => match[1] ?? '')
```
- **[实测]** `你 好 吗` → `你好吗`（一次 `replaceAll` 内连续删除）；`您 好` → `您好`；`a b` 不变（`a` 不在左字符类）。
- 字符类含 `\u3000`（但步 4 已把 `\u3000` 折成半角空格）与 `\uFF00-\uFFEF`（全角符号、半角片假名）。

**兜底分支（必须移植的 3 处）**
1. N:139-141：步 1 后为空 → 直接返回 `""`（不走剥尾/折宽/233/666）。
2. N:147-149：`if (end == 0) end = text.length;` → **纯标点串不被清空**，回退全长（**[实测]** `。。。`、`,,,`、`…`、`♂♀` 均保持原样）。
3. N:154：`_widthTable[char] ?? char`。

### 不确定 / 推测

- **[实测+推测]** `;`/`:`/`!`/`?`/`,` 的逆向映射是表结构的拷贝产物（pakku 原表遗留）。其中只有 `;` `:` 会真正产生可观察差异（`,` `!` `?` 的剥尾集同时含半角与全角形态，被抵消）。**实现时照抄 N:37-133 全部 95 条即可**，不要「优化」成纯 U+FF01–FF5E 折叠。
- **[实测]** UTF-16 vs rune 的边界：`normalize('2333😀')` → `2333😀`（emoji 不剥）；`😀` 的 `length=2`（UTF-16）但 `runes.length=1`。我另写了一份 **rune 级等价实现**与源码版对 65 个边界用例（含 `ＡＢＣ`、`2333：`、`你\u3000好`、emoji）**逐例比对，全部一致（diffs=0）** → 结论：**用 `Vec<char>`/rune 语义重写是安全的**，包括 `_endingChars` 的剥尾循环。唯一理论差异是「非 BMP 字符的代理对参与剥尾」，但集合内全是 BMP 单字符，两实现等价。

---

## 2. similarity_matcher.dart — 四级判定

### 可直接实现的事实

**顶层常量与短路顺序（S:10-80）**

```dart
S:10:  static const int _hashMod = 1007;
S:20-22:  if (!config.crossMode && source.mode != target.mode) return null;     // 级 0 模式闸门
S:26-31:  if (sourceText.normalizedText == targetText.normalizedText)         // 级 1 精确
            return DanmakuSimilarityMatchResult(reason: exact, distance: 0);
S:33:      final lenSum = sourceText.charLength + targetText.charLength;
S:35-44:  if ((charLenDiff).abs() <= config.maxDistance) {                    // 级 2 前置门
            charDist = _bagDistance(charCounts...); if (_withinDistance(charDist, lenSum)) → charDistance;
S:46-62:  if (config.usePinyin && (pinyinLenDiff).abs() <= config.maxDistance) {   // 级 3 前置门
            pinyinDist = _bagDistance(pinyinCounts...); if (_withinDistance(pinyinDist, pinyinLenSum)) → pinyinDistance;
S:64-77:  if (config.maxCosine <= 100) {                                     // 级 4 前置门
            final noCommonChar = charDist != null && charDist >= lenSum;
            if (!noCommonChar) { cosine = _cosineSimilarity(...); if (cosine >= config.maxCosine) → cosineDistance; }
S:79:      return null;
```
- 级 0：`!crossMode` 且 mode 不等 → 立即 null。`crossMode=true` 时**完全不做** mode 判定。
- 级 1：`normalizedText` 逐字符相等（区分大小写、区分空白）。
- 级 2 前置门：**字符 rune 数差 ≤ `maxDistance`**；级 3 前置门：`usePinyin` **且 pinyin 长度差 ≤ `maxDistance`**（同一参数，量纲是音节数）；级 4 前置门：`maxCosine <= 100`（101 = 禁用）。
- 级 4 守卫：**复用**级 2 的 `charDist`；`charDist != null && charDist >= lenSum` 时跳过余弦。若级 2 前置门未通过（`charDist == null`），守卫**失效**，余弦照算 —— 与 pakku 原版（无条件算 charDist）的已知差异，**照抄**。第一个非 null 的级即结果，无最优选择逻辑。

**字符距离 = O(n+m) 词频差，不是编辑距离 DP（S:126-137）**

```dart
S:126-137:  int _bagDistance(Map<int,int> source, Map<int,int> target) {
              var distance = 0;
              for (final entry in source.entries) distance += (entry.value - (target[entry.key] ?? 0)).abs();
              for (final entry in target.entries) if (!source.containsKey(entry.key)) distance += entry.value;
              return distance;
            }
```
```
d = 0;  for (k, vs) in source: d += |vs - target.get(k, 0)|;  for (k, vt) in target: if k ∉ source: d += vt
```
- 值域 `0 ≤ d ≤ lenSum`（以 rune 计）。**键是 rune 码点**（C:33-45，`runes.toList()` → `countTokens`），不是 UTF-16 单元。S:106-110 的 `charDistance`/`pinyinDistance` 包装**主路径未调用**（可省）。
- **[推测]** 注释 S:117-118 称之为 pakku 的 O(n) 近似；它不是真编辑距离（不满足三角不等式），不要替换成 Levenshtein。

**两个阈值的精确公式（S:119-124）**

```dart
S:119-124:  bool _withinDistance(int distance, int lenSum) {
              final minDanmakuSize = max(1, config.maxDistance * 2);
              return lenSum < minDanmakuSize ? distance < config.maxDistance * lenSum / minDanmakuSize
                                             : distance <= config.maxDistance;
            }
```
- `minDanmakuSize = max(1, 2*maxDistance)`（默认 5 → 10）。
- 长句（`lenSum >= minDanmakuSize`）：`distance <= maxDistance`。短句：`distance < maxDistance * lenSum / minDanmakuSize`（**严格 <**，Dart `/` 是 **double 除法**）。
- Rust 精确等价（避免浮点）：`distance * minDanmakuSize < maxDistance * lenSum`（交叉相乘）。改用整数除法 `<= (maxDistance*lenSum)/minDanmakuSize` 在 `floor` 边界可能差 1，**不要**。
- `maxDistance=0`：`minDanmakuSize=1`；非空串 → `distance <= 0`（仅同 bag）；空串对 → 恒 false。同时**级 3 前置门 `<=0` 也被关掉**（S:47 同一参数）。级 3 第二参数是 **pinyin 长度和**（音节数），与字符长度不同量纲。

**2-gram / hashMod / 环绕（S:82-96）**

```dart
S:10:  static const int _hashMod = 1007;
S:82-96:  static List<int> buildGramTokens(String text) {
            if (text.isEmpty) return const <int>[];
            final runes = text.runes.toList(growable: false);
            final grams = <int>[];
            var previous = runes.last % _hashMod;      // 首尾环绕：以最后一个 rune 起手
            for (final rune in runes) {
              final current = rune % _hashMod;
              grams.add(previous * _hashMod + current);
              previous = current;
            }
            return grams;
          }
```
- `hashMod = 1007`。生成式 `g_i = (r_{i-1} % 1007) * 1007 + (r_i % 1007)`，其中 `r_{-1} := r_last`（**从左到右**遍历；第一个 gram 由「尾字符 → 首字符」构成）。
- **gram 数 = rune 数**（不是 n−1）：`[r0,r1,r2]` → `g0=(r2%m)*m+r0%m`, `g1=(r0%m)*m+r1%m`, `g2=(r1%m)*m+r2%m`。单字符文本也产出 1 个 gram（`g0=(r0%m)*m+r0%m`）。token 值域 `[0, 1013048]`。
- 计数用 `HashMap<int,int>`（S:98-104）；级 4 结果与遍历顺序无关。`gramCounts`/`gramSelfDot` 在 `prepareText` 预计算（C:34-40，`Σ v²`）。

**余弦整数化（S:139-169）**

```dart
S:143-168:  final y = source.gramSelfDot;  final z = target.gramSelfDot;
            if (y == 0 || z == 0) return 0;               // 空串 / 零向量
            var small = source.gramCounts; var large = target.gramCounts;
            if (small.length > large.length) { swap }     // 遍历较小 map，语义不变
            var x = 0;
            for (final entry in small.entries) { final other = large[entry.key]; if (other != null) x += entry.value * other; }
            if (x == 0) return 0;                          // 无公共 gram
            final score = (100 * x * x) / (y * z);
            return score.floor();                          // floor，不是 round
```
- 返回 **`floor(100·x²/(y·z))`**，∈ `[0,100]`。分母为 0 由 S:145 提前拦截（两分支都返回 `0`）。
- 优化：遍历较小的 map（语义不变）；`y/z` 读**预计算自点积**，不是现算。
- **阈值语义：`cosine >= maxCosine` 命中（闭区间，整数比较）**（S:70）。默认 45 ⟺ 归一化余弦 ≥ 0.45。`maxCosine=101` 关闭该级（S:64）。**[推测]** `maxCosine=0` 时任何有公共 gram 的对都命中（`0>=0`），属极端配置，照抄即可。

**返回值**（M:79-87）：`{reason: DanmakuMergeReason, distance: int}`，`reason ∈ {exact,charDistance,pinyinDistance,cosineDistance}`（M:6-11）。调用方只看 null 与否（C:128-133/169-173），reason 仅调试用。

### 不确定 / 推测

- **[推测]** 级 4 守卫的 `>= lenSum` 判据等价于「两 bag 无公共键」；由于 `d ≤ lenSum`，等号仅在同长且完全无交集时成立。若 `lenSum` 被级 2 前置门挡住，守卫失效 → 仍计算余弦，这是 PiliNara 的剪枝副作用。
- **[推测]** `_hashMod=1007` 不保证 gram 注入性（`1007² = 1014049 > 0x10FFFF`），不同 rune 对可能碰撞；**必须照抄**拼接式 `prev*1007 + cur`（不可用 `^` 或 `*31`）。

---

## 3. clusterer.dart — 分段聚类

### 可直接实现的事实

**数据结构（C:62-77）**

| 名称 | 类型 | 行 |
|---|---|---|
| `current` / `next` | `List<DanmakuElem>`（`List.from(...)..sort(progress asc)`） | C:62-65 |
| `output` | `List<DanmakuElem>` | C:67 |
| `activeClustersFlat` | `ListQueue<Cluster>?`（crossMode 时非 null） | C:69-70 |
| `activeClustersByMode` | `Map<int, ListQueue<Cluster>>?`（crossMode 时 null；本模式用） | C:71-72 |
| `exactMatchMap` | `Map<String, Cluster>`，键 C:76-77：crossMode ? `normalizedText` : `'${mode}:${normalizedText}'` | C:74 |
| `_matcher` / `_prepareText` | `DanmakuSimilarityMatcher` / `Function(String)`（可注入缓存） | C:19-26 |

- `DanmakuMergeCluster`（M:89-99）：`root`（首成员）、`peers: List<Candidate>`（构造即 `[root]`）、`int get progress => root.progress`、`add`。
- 队列内簇按 **root.progress 升序**（元素按序处理、新簇追加队尾）→ `flushExpired` 只看队首。

**flushExpired（C:86-103）**

```dart
C:90-93/97-99:
    while (activeClustersFlat!.isNotEmpty &&
        currentProgress - activeClustersFlat.first.progress > config.windowMs) { removeCluster(...); }
    // 非 crossMode：对 activeClustersByMode 的 every 桶做同样循环
```
- 比较符 **`>`（严格大于）**，不是 `>=` → 差 == windowMs 的簇**仍保留**。
- 比较对象：**当前处理的 element.progress** 减 **队首簇的 root.progress**（不是簇内最新/最大 progress）。
- `removeCluster`（C:79-84）：`output.add(_buildRepresentative(cluster))` 并把每个 peer 的 key 从 `exactMatchMap` 删除。
- 非 crossMode 时**遍历所有桶**执行 flush（每个元素前调用，C:106/150）。

**匹配组合：exact → 相似度（簇内只与 root 比）**

```
for element in current:                      # C:105
  flushExpired(element.progress)             # C:106
  if !_isMergeable(element): output.add(element); continue    # C:107-110
  cand = _toCandidate(element, segmentIndex) # C:112（此处才准备文本）
  if exactMatchMap[key(cand)] exists: cluster.add(cand); continue   # C:115-120
  对 searchSpace 中每个簇（插入顺序 = 较早簇优先）：                # C:122-134
     if matcher.match(cand, cluster.root) != null:
        cluster.add(cand); exactMatchMap[key] = cluster; break
  都未命中 → 新建簇，登记 map，追加到 flat 或 mode 桶          # C:136-144
```
- **相似度只与 `cluster.root` 比较**（C:127、C:168），与其它 peer 无关 → 以首成员为锚。
- **先到先得/最早簇优先**，不取最优分数。
- exact 命中路径**不校验 mode**（非 crossMode 下 key 已含 mode，等价安全）且不改其它状态。

**`_isMergeable` 跳过清单（C:192-209，逐条）**

```dart
C:193-208:  if (element.isSelf) return false;                            // 无条件
            if (element.mode == 8 || element.mode == 9) return false;      // 无条件
            if (config.skipSubtitle && element.pool == 1) return false;    // 字幕池
            if (config.skipAdvanced && element.mode == 7) return false;    // 高级弹幕
            if (config.skipBottom && element.mode == 4) return false;      // 底部弹幕
            return true;
```
- 默认 `skipSubtitle=true`、`skipAdvanced=true`、`skipBottom=false` → **默认会合并底部弹幕 (mode 4)**。
- current 段不可合并 → `output.add(element)`（C:107-110）；next 段不可合并 → `continue`（C:151-153，既不输出也不合并）。判断在 `_toCandidate` **之前** → 不浪费归一化开销。

**代表弹幕（C:219-256）**

```dart
C:222-225:  final representative = representativePeer.element.deepCopy()
              ..content = chosenText ..count = cluster.peers.length;
C:229-231:  final index = ((cluster.peers.length * config.representativePercent) / 100)
                .floor().clamp(0, cluster.peers.length - 1);
C:236-255:  String _chooseText(cluster) {
              if (cluster.peers.length == 1) return cluster.root.element.content;
              final textCounts = <String,int>{}; var bestCount = 0; var bestTexts = <String>[];
              for (final peer in cluster.peers) {
                final count = (textCounts[peer.normalizedText] ?? 0) + 1;   // 频次键 = 归一化文本
                textCounts[peer.normalizedText] = count;
                if (count > bestCount) { bestCount = count; bestTexts = <String>[peer.element.content]; }
                else if (count == bestCount) { bestTexts.add(peer.element.content); }
              }
              bestTexts.sort((a, b) => a.length.compareTo(b.length));       // 原始文本长度升序
              return bestTexts[bestTexts.length ~/ 2];                      // 上中位（偶数取偏大下标）
            }
```
- `count = peers.len()`（含 root 与 next 段成员）；`progress` 及所有其它字段取自 `peers[index]` 的**整条深拷贝**。
- `index = floor(n * percent / 100)` 再 clamp 到 `[0, n-1]`。默认 20%：n=1→0, n=4→0, n=5→1, n=10→2, n=19→3。`peers` 顺序 = 插入顺序 = progress 升序（**不是**严格「时间百分位」）。
- 同频决出：`bestTexts` 收集所有达到当前最高频的出现（`bestCount` 增大时**重置**列表），故同一文本按出现次数重复进入列表；再按**原始文本长度升序**排序取 `len ~/ 2`（**上中位**）。返回的是 `element.content`（原始文本），不是归一化文本；`bestTexts` 非空。

**段边界窥视（next-chunk prefix）**

```dart
C:149-175:  for (final element in next) {
              flushExpired(element.progress);
              if (!_isMergeable(element)) continue;
              final candidate = _toCandidate(element, segmentIndex + 1);
              if (exactCluster != null) { exactCluster.add(candidate); continue; }
              final searchSpace = crossMode ? activeClustersFlat!
                                  : (activeClustersByMode![candidate.mode] ?? const []);
              for (cluster in searchSpace) { if (match(candidate, cluster.root) != null) { add; map; break; } }
              // 未命中：不建新簇（与 current 段不同）
            }
```
- **取法在调用方**（`controller.dart:263-277`）：`lastProgress = max(current.progress)`；`nextSegmentPrefix = next 段中 progress < lastProgress + _mergeWindowMs` 的元素（**严格 `<`**；`_mergeWindowMs = mergeDanmakuWindowSeconds*1000`）。
- **必须等下一段到手**：`controller.dart:251-261`，非文件源、非末段、且 `segmentIndex+1` 既不在 `_rawDmSegMap` 也不在 `_missingSeg` → **直接 return（推迟本段合并）**；文件源跳过等待。
- next 元素**永不产生输出**（只为影响计数/频次/时间位移），由下一段自己的调用输出一次；`flushExpired` 用 next 元素 progress，可能提前淘汰簇。
- 收尾（C:177-187）：crossMode 下清空 flat；非 crossMode 下清空**所有**桶，全部 emit；最后 `output.sort(progress asc)`（C:188）。前置闸门（C:58-60）：`!enabled || current.isEmpty` → **原样返回入参 `currentSegment`**（不排序、不拷贝）。

### 不确定 / 推测

- **[推测]** `>` 与调用方 `<` 的配套会留下「差 ∈ (windowMs, lastProgress+windowMs)」的窄带漏合并，属设计代价而非缺陷。
- **[推测]** `count` 字段是 PiliNara 私有扩展（proto tag 100，`v1.pb.dart:1502-1509`，int32），B 站原始响应不含；Rust 端需自行决定是否保留。
- **[推测]** `_chooseText` 对「同文本多次入列」的行为是 `count == bestCount` 判据的副产物；若用「先分组再取中位」写成等价实现，在频次并列的不同文本上可能得到不同结果（Dart：长度升序后取上中位 ≈ 偏长）。
- **[推测]** Rust 若用稳定排序而 Dart 用非稳定排序，在**同 progress 元素**上 `peers` 顺序可能不同 → 代表弹幕选取（`index`）可能不同。这是无法完全对齐的已知风险点。

---

## 4. models.dart — 数据模型与缓存

### 可直接实现的事实

**`DanmakuPreparedText`（M:39-61）**：`normalizedText: String`(M:50)、`charLength: int`(M:55, rune 数)、`charCounts: Map<int,int>`(M:56)、`gramCounts: Map<int,int>`(M:57)、`gramSelfDot: int`(M:58, `Σ v²`)、`pinyinLength: int`(M:59)、`pinyinCounts: Map<int,int>`(M:60)。
- **该类没有缓存字段**；它本身就是「缓存体」，按**文本**（不是按簇）构建一次。
- **实际缓存位置与键**：`worker_entry.dart:28` `final preparedTextCache = <String, DanmakuPreparedText>{}`，键 = **`element.content` 原始串**（`worker_entry.dart:58-61` `putIfAbsent`），**生命周期 = isolate 全程、永不清理**。clusterer 默认路径**无缓存**（C:20-22 裸调用）。pinyin 层另有 `Map<String,List<int>> _cache`（P:26-30），键 = `encode` 的入参（C:41 传 `normalizedText`）。缓存键**不含 mode**（`prepareText` 只吃文本，C:28-31）；`gramSelfDot` 由 `gramCounts` 派生，不是独立键。

**`DanmakuMergeCandidate`（M:63-77）**：`element`（引用，非拷贝）、`segmentIndex`（current 段为入参，next 段 `+1`）、`prepared`；getter `normalizedText/mode/progress`。`segmentIndex` 除构造外**未被读取**（**推测**：仅供调试）。`DanmakuMergeCluster`（M:89-99）：`root`、`peers: List<Candidate>`（构造即 `[root]`）、`get progress => root.progress`、`add`。

**`DanmakuElem`（`v1.pb.dart:1310-1519`）**：算法**读写**的只有 —— `progress`(int32 ms, tag 2, 1330-1337)、`mode`(int, tag 3, 1339-1346)、`pool`(int, tag 11, 1411-1418)、`content`(String, tag 7, 1375-1382)、`isSelf`(bool, **tag 101 私有**, 1511-1519)、`count`(int32, **tag 100 私有**, 1502-1509，写 = `peers.len()`)。其余 `id/fontsize/color/midHash/ctime/weight/action/idStr/attr/likeCount/animation/extra/colorful/type/oid/dmFrom`（tag 1,4,5,6,8,9,10,12,13,15,22,23,24,25,26,27）**仅被 `deepCopy()` 整体携带**。

### 不确定 / 推测

- **[推测]** 缓存放在 isolate 而非 clusterer 是为了跨 segment 复用（重复弹幕多），代价是无上限增长；换 LRU 只影响性能不影响结果。
- **[推测]** `pinyin_encoder._cache` 与 `DanmakuPreparedText.pinyinCounts` 是两份内存；Rust 只需保留 bag（token 序列无外部消费者）。

---

## 5. pinyin_encoder.dart — 拼音 token 编码

### 可直接实现的事实

```dart
P:21-22:  static const String _assetPath = 'assets/danmaku_merge/pinyin_dict.txt';
          static const int _tokenBase = 0xE000;
P:29-48:  List<int> encode(String text) => _cache.putIfAbsent(text, () {
            final tokens = <int>[];
            for (final rune in text.runes) {
              final mapped = _dict[rune];
              if (mapped != null) { tokens.addAll(mapped); }            // 多音字：1~2 个 token 全部追加
              else if (rune >= 0x41 && rune <= 0x5A) { tokens.add(rune + 32); }  // 'A'-'Z' → 小写
              else { tokens.add(rune); }                                 // 其它 rune 原样透传码点
            }
            return List<int>.unmodifiable(tokens);
          });
P:51-68:  final lineRe = RegExp(r'^\{0x([0-9a-fA-F]+), \{(\d+), (\d+)\}\},?$');
          ... codePoint = int.parse(g1, radix:16); primary = g2; secondary = g3;
          tokens = [0xE000 + primary]; if (secondary != 0) tokens.add(0xE000 + secondary);
          _dict[codePoint] = List<int>.unmodifiable(tokens);
```
- **编码公式**：`token = 0xE000 + index`（index = 字典中的整数编号）。
- **多音字**：不做读音选择，**把 primary 与 secondary 两个 token 都追加**（secondary==0 时只 1 个）。序列长度会**超过字符数**。
- **ASCII**：仅 `A`–`Z` 折小写（`+32`）；`a`–`z`、数字、标点**原样透传**（所以 `'A'` 与 `'a'` 都 → token 0x61）。
- **非字典汉字**（`_dict` 未命中且非 A–Z）：码点**原样**作为 token。
- **字典解析格式（`assets/danmaku_merge/pinyin_dict.txt`，139447 字节）**：

```
{0x554a, {1, 0}},
{0x963f, {1, 0}},
{0x9515, {1, 0}},
{0x57c3, {2, 0}},
{0x6328, {2, 0}},
```
- 共 **6763 行**，全部匹配 `lineRe`，无空行/注释/BOM（实测 `non_matching=0`）；行尾逗号可选（末行 `{0x9adf, {6, 36}},` 有、`{0x9adf, {6, 36}}` 亦可）。其中 **6629 行 secondary ≠ 0**（98%）→ **[推测]** 本字典的 secondary 并非「罕用读音」，而是第二个候选音素编号（`primary=声母韵母编号`, `secondary=声调/次读音编号`）；同一声节的两个 token 都在 bag 里，只有两侧都同音才显著降低 bag 距离。

**「不做拼音」的影响（明确回答）**
- 默认 `usePinyin=true`，所以默认配置下**级 3 参与**。
- 跳过方式：`config.usePinyin` 恒 false（或删除级 3 路径）。跳过后的行为：只剩 **级 1 exact → 级 2 字符 bag → 级 4 2-gram 余弦**。
- 级 2/级 4 的行为**完全不受影响**（用 `charCounts`/`gramCounts`）。
- **陷阱**：若你保留 `pinyinLength/pinyinCounts` 但填 0，级 3 的前置门 `|0-0| <= maxDistance` 恒真 → 会对「两个空 bag」跑 `_withinDistance(0, 0)`：`minDanmakuSize>=1`、`lenSum=0<minDanmakuSize` → 走短句分支 `0 < maxDistance*0/minDanmakuSize = 0` → false，**不会**误命中。但仍属隐患（一旦你改了填值就会变），**推荐统一走 `usePinyin=false`**。
- 效果差异 **[推测]**：级 3 主要吞并同音错别字/谐音弹幕；关掉后由级 4 兜底 → 合并率下降，集中在错字类。若要补偿可下调 `maxCosine`（需实测）。
- 成本：字典 13.9 万字节、6763 条，解析一次 + 每文本 encode（+ isolate 级缓存），内存几百 KB 量级 → **建议直接实现**（代价低，且默认开启）。

### 不确定 / 推测

- **[推测]** `0xE000`（Unicode 私用区起点）用于让「拼音 token」与「原样透传码点」在同一整数域可区分；由于未查证 secondary 最大值，无法断言不会与透传码点碰撞。Rust 若换成独立枚举会破坏这个隐式假设。
- **[推测]** 字典只含整数编号，**不含声母/韵母表**，因此无法用第三方拼音库重建等价 token。**移植必须携带同一份 `pinyin_dict.txt`**，否则级 3 结果不可比。

---

## 6. 移植到 Rust 的坑

1. **rune vs byte vs UTF-16（最高优先）**：Dart `String[i]` 是 UTF-16 单元、`.runes` 是码点；Rust 索引是 UTF-8 字节。受影响：N:144/152-155、C:33、S:87-90、P:34。**统一用 `Vec<char>`**。[实测] rune 级重写与源码版在 65 个边界用例上 **0 差异**，安全。
2. **Dart `/` 是 double 除法**：S:122 `distance < maxDistance*lenSum/minDanmakuSize` 与 S:167 `(100*x*x)/(y*z)` 都是浮点。S:167 用 `floor` 与整数除法等价（非负），**S:122 不等价** → 改写成 `distance * minDanmakuSize < maxDistance * lenSum`（交叉相乘，精确）。
3. **整数宽度与除零**：Dart `int` 是 64 位 → Rust 用 `i64`/`u64`，**禁用 `u32`**（`100*x*x` 可达 ~1e14）。务必保留 S:145 `y==0||z==0` 与 S:163 `x==0` 提前返回，避免除零 panic。
4. **`abs()` 类型**：S:129 是 `int - int` 再 `.abs()` → Rust 用 `i64` 相减后 `unsigned_abs()`；**不要** `usize` 相减（panic/wrap）。
5. **哈希容器顺序无关**：两个算法都是纯求和 → `HashMap`/`BTreeMap`/排序 `Vec` 皆可（只影响 S:151-155 的 `small/large` 选择）。唯一与输入顺序相关的是 `bestTexts`（C:243-252）。
6. **大小写只折 A–Z**：不要 `str::to_lowercase()`（会折 `Σ`/`Ä`，Dart 只在 P:39-40 折 `0x41..0x5A`）→ 用 `if c.is_ascii_uppercase() { c + 32 }`。
7. **宽度折叠照抄 95 条（N:37-133）**：保留 5 条逆向映射（`!`, `;`, `:`, `,`, `?` → 全角）。[实测] `你好;`→`你好；`、`2333;`→`2333；`（不触发 233 规整）。若用「−0xFEE0」写法，必须排除 5 个槽位并补 `U+3000` 与 5 条逆向（89+1+5=95）。
8. **顺序不可交换**：剥尾**先于**折宽（N:143-157）；剥尾长度归零要回退全长（N:147-149）。
9. **正则**：Dart `$` 默认语义与 Rust 一致（[实测] `'^6{3,}$'` 不匹配 `666\n`）；`^23{2,}$`/`^6{3,}$` 建议手写；`_cjkSpaceRe` 用 `Regex::replace_all` + 字符类 `[\u{3000}-\u{9FFF}\u{FF00}-\u{FFEF}]`，并测试 `"A B C"` 一次全删。
10. **深拷贝与私有字段**：`deepCopy()`（C:222）= 整条消息深拷贝 + 改 `content`/`count` → Rust `#[derive(Clone)]` 后改两字段（别把 `Arc` 当深拷贝）。`count`/`isSelf` 是 PiliNara 私有扩展（tag 100/101）→ **B 站原始 API 没有它们**（`isSelf=false`），「跳过自己的弹幕」需 Rust 端自建标记。
11. **排序稳定性**：Dart VM `List.sort` **非稳定**（C:62-65、C:188）→ 同 progress 的 `peers` 顺序与 Rust 稳定排序可能不同，进而影响代表弹幕 `index`。**建议 Rust 用稳定排序**并接受这一已知差异。
12. **空输入提前返回**（C:58-60）：Dart 返回**入参本身**（未排序）→ Rust 若 `&[T] -> Vec<T>` 需 clone，但**不要**在此路径排序。
13. **`skipBottom` 默认 false** → 默认**合并** mode 4 底部弹幕，别凭直觉改成 true；`skipSubtitle`/`skipAdvanced` 默认 true。
14. **段调度耦合**：依赖调用方保证 `nextSegmentPrefix` 就绪（`controller.dart:251-277` 的推迟 + `< lastProgress+windowMs` 取法）。省略该等待只会**静默降低合并率**。next 前缀元素**不产生输出**，由下一段调用输出一次 —— 缓存复用写错会造成重复或丢失。
15. **prepared 缓存无上限**（`worker_entry.dart:28`）→ Rust 建议加 LRU（影响性能不影响结果）。
16. **拼音必须同源**：token 编号空间私有，第三方拼音库不可替代；要么带 `pinyin_dict.txt`（6763 行），要么关 `usePinyin`。
17. **窗口边界**：`flushExpired` 用 `>`、next 前缀用 `<`，都严格；默认 `windowMs=20000`，别写成 `>=`/`<=`。
18. **调试可观测**：保留 `reason` 枚举便于对拍；W:44-57 的键名可直接做 Rust 配置的 serde 字段名。

### 附：最小对拍用例（归一化结果均为 **[实测]**）
`你好,`→`你好`；`你好，`→`你好`；`你好;`→**`你好；`**；`你好:`→**`你好：`**；`2333，`→`23333`；`2333:`→`2333：`（不触发 233 规整）；`2333`→`23333`；`233`→`233`（不匹配 `^23{2,}$`）；`666`→`66666`；`。。。`→`。。。`（纯标点回退全长）；`你 好 吗`→`你好吗`；`您 好`→`您好`；`2333😀`→`2333😀`；`ＡＢＣ`→`ABC`。

> `"2333"` vs `"23333"`：归一化后同为 `"23333"` → **级 1 exact**；`"233"` vs `"23333"`：字符 bag 距离 2 ≤ maxDistance(5) → **级 2**。
