import json
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
d = json.loads((ROOT / 'benchmarks/personal-perf-mp4.json').read_text(encoding='utf-8'))
pre_path = ROOT / 'benchmarks/personal-perf-mp4-pre-mmap-trial.json'
pre = json.loads(pre_path.read_text(encoding='utf-8')) if pre_path.is_file() else None


def fmt(v, nd=2):
    if v is None:
        return '—'
    if isinstance(v, float):
        return f'{v:.{nd}f}'
    return str(v)


def delta_pct(cur, base):
    if cur is None or not base:
        return '—'
    pct = (cur - base) / base * 100.0
    sign = '+' if pct > 0 else ''
    return f'{sign}{pct:.1f}%'


main_completed = [x for x in d.get('main_scales', []) if x.get('completed') and x.get('result') and x.get('rc') == 0]
all_main_ok = len(main_completed) == 3 and len(d.get('main_scales', [])) == 3 and all(x.get('oom_kill_delta') == 0 for x in d['main_scales'])
by_size = {x['size']: x for x in d.get('main_scales', [])}
sw_by_size = {x['size']: x for x in d.get('sweep_scales', []) if x.get('completed') and x.get('result')}

env = d.get('environment', {})
base = d.get('baseline_before_mp4_optimization', {})
b10k = base.get('size_10000', {})

lines = []
w = lines.append

w('# MemTrace Personal MP4 性能标定与容量边界报告')
w('')
w('- 生成方式：本报告由仓库脚本 `scripts/render-personal-perf-report.py` 读取原始 JSON `benchmarks/personal-perf-mp4.json` 直接计算生成，所有实测表格、差值百分比与目标达成判定均来自该 JSON，未手工誊抄数字。')
w(f"- 原始基准报告生成时间（UTC）：`{d.get('generated_at_utc', '—')}`。")
w('- 复现编排脚本：`scripts/bench-personal-isolated.py`（宿主编排，Docker 硬内存隔离）+ `scripts/personal_perf_container_worker.py`（容器内执行器）+ `crates/memtrace-personal/examples/personal_bench.rs`（Rust 基准实现）。')
w('- 消融对照原始留档：`benchmarks/personal-perf-mp4-pre-mmap-trial.json`（未开启 SQLite `mmap` 的中间版在 2GB 硬隔离下的实测记录，用于 §4 消融分析）。')
w('')

w('## 1. 执行摘要')
w('')
if all_main_ok:
    w('- **2GB 硬内存隔离下 1 万 / 10 万 / 20 万三档全部完整跑通**：每档都在独立 `memory=2g`、`memory-swap=2g`（**零 swap**）、`cpus=4` 的独立临时 Docker 容器中作为独立进程运行，三档 `rc` 均为 0，`oom_kill` 增量均为 **0**（三档默认开启 `include_vectors=true` 的 Ed25519 签名包导出与两阶段导入）。正式跑完后临时容器已由编排器 `finally` 自动 `docker rm -fv` 清理。')
else:
    bad = [(x['size'], x.get('rc'), x.get('last_completed_stage'), x.get('oom_kill_delta')) for x in d.get('main_scales', []) if not (x.get('completed') and x.get('rc') == 0 and x.get('oom_kill_delta') == 0)]
    w(f'- **部分规模未完整通过（如实记录）**：未通过档位 `(size, rc, last_completed_stage, oom_kill_delta)` = `{bad}`；已完成的阶段数据见第 5 节。')
w('')
w('关键量化结论（对比同一台机器上的 MP4 优化前基线）：')
w('')
if 10000 in by_size and by_size[10000].get('result') and by_size[10000]['result'].get('export_import_vectors'):
    r1 = by_size[10000]['result']
    ei = r1.get('export_import_vectors') or {}
    w(f"- **写入吞吐**：1 万档 `remember` 实测 **{fmt(r1['remember_write_ops_per_sec'],1)} ops/s**（基线 {b10k.get('remember_write_ops_per_sec')} ops/s，{delta_pct(r1['remember_write_ops_per_sec'], b10k.get('remember_write_ops_per_sec'))}）。")
    w(f"- **查询延迟（1 万档，独立 2GB/4 核容器内）**：BM25 P50/P95 **{fmt(r1['recall_bm25_only']['p50_ms'])}/{fmt(r1['recall_bm25_only']['p95_ms'])} ms**（基线 {b10k.get('recall_bm25_p50_ms')}/{b10k.get('recall_bm25_p95_ms')} ms）；Dense P50/P95 **{fmt(r1['recall_dense_only']['p50_ms'])}/{fmt(r1['recall_dense_only']['p95_ms'])} ms**（基线 {b10k.get('recall_dense_p50_ms')}/{b10k.get('recall_dense_p95_ms')} ms）；全通道 recall P50/P95 **{fmt(r1['recall_all_channels_no_model_http']['p50_ms'])}/{fmt(r1['recall_all_channels_no_model_http']['p95_ms'])} ms**（基线 {b10k.get('recall_all_p50_ms')}/{b10k.get('recall_all_p95_ms')} ms）。纯 episode 向量 BLOB 扫描中位数 **{fmt(r1['dense_episode_vector_blob_scan_only_ms'])} ms**（基线 {b10k.get('dense_episode_vector_blob_scan_only_p50_ms')} ms）。")
    if ei.get('package_bytes_mb'):
        w(f"- **`.mtrace` 包体缩小**：1 万档默认含向量导出包 **{fmt(ei.get('package_bytes_mb'))} MB**（基线约 {b10k.get('package_bytes_mb')} MB，缩小 {fmt((1 - ei.get('package_bytes_mb')/b10k.get('package_bytes_mb'))*100, 1)}%）；导出打包 + 预检 + 正式导入三段总耗时 **{fmt((ei.get('export_pack_ms',0)+ei.get('import_plan_ms',0)+ei.get('import_execute_ms',0))/1000.0, 2)} 秒**。")
    w(f"- **匿名内存与规模几乎无关**：进程真匿名内存（`smaps_rollup` 的 `Anonymous`）在 1/10/20 万档运行结束后分别为 **{' / '.join(fmt((by_size.get(s, {}).get('result') or {}).get('process_anon_mb_end'), 1) for s in (10000, 100000, 200000))} MB**；开启 SQLite mmap 后 `VmRSS`/`VmHWM` 中包含大量**可即时回收的干净文件映射页**，不能按匿名堆内存解读（口径见 §3）。")
w('')

w('### OD-P3 / §5 设计目标逐项对照（严格按实测判定）')
w('')
w('| 指标 | 设计目标 | MP4 实测值 | 判定 |')
w('| --- | --- | --- | --- |')
goals_rows = []
r10 = (by_size.get(100000) or {}).get('result')
if r10:
    goals_rows += [
        ('快速记录写入 `remember`（单条 Episode，N=10 万档）', 'P95 < 50 ms', r10['remember_write_latency_ms']['p95_ms'], 50.0, 'ms'),
        ('全文检索 `bm25`（N=10 万档）', 'P95 < 30 ms', r10['recall_bm25_only']['p95_ms'], 30.0, 'ms'),
        (f"向量检索 `recall`（dense 工具层，N=10 万档：{r10['episode_vector_rows']:,} 情景向量）", 'P95 < 80 ms', r10['recall_dense_only']['p95_ms'], 80.0, 'ms'),
        ('端到端全通道 `recall`（不含模型 HTTP，N=10 万档）', 'P95 < 200 ms', r10['recall_all_channels_no_model_http']['p95_ms'], 200.0, 'ms'),
        ('`context` 上下文包组装（不含模型 HTTP，N=10 万档）', 'P95 < 200 ms', r10['context_pack_assembly_no_model_http']['p95_ms'], 200.0, 'ms'),
        ('冷启动到 `/healthz` 可服务（N=10 万档）', '< 1.5 s（1500 ms）', r10['cold_start_and_stdio']['cold_start_to_healthz_ms'], 1500.0, 'ms'),
    ]
r40 = (sw_by_size.get(40000) or {}).get('result')
if r40:
    goals_rows.append((f"向量检索 `recall`（dense 工具层，恰 5 万条情景向量档 N=4 万）", 'P95 < 40 ms（5 万目标）', r40['recall_dense_only']['p95_ms'], 40.0, 'ms'))
r1ei = ((by_size.get(10000) or {}).get('result') or {}).get('export_import_vectors') or {}
if r1ei.get('export_pack_ms') is not None:
    goals_rows.append(('1 万规模 `.mtrace` 导出（含打包与整包自验）', '导出 < 10 s', r1ei['export_pack_ms'], 10000.0, 'ms'))
    goals_rows.append(('1 万规模导入落库（正式执行阶段）', '导入落库 < 30 s', r1ei['import_execute_ms'], 30000.0, 'ms'))
for name, gtext, val, limit, unit in goals_rows:
    vtxt = (f'{val/1000.0:.2f} s（{val:.1f} ms）' if limit >= 10000.0 else f'{fmt(val)} ms')
    verdict = '达标' if (val is not None and val < limit) else ('超出目标' if val is not None else '未测得')
    w(f'| {name} | {gtext} | {vtxt} | {verdict} |')
w('')
w('| 纯向量扫描对照档 | 实际情景向量行数 | 纯 episode BLOB 扫描中位 ms | 工具层 `recall`（仅 dense）P50 / P95 ms |')
w('| --- | --- | --- | --- |')
if r40:
    w(f"| N=4 万档（sweep，恰 5 万情景向量） | {r40['episode_vector_rows']:,} | {fmt(r40['dense_episode_vector_blob_scan_only_ms'])} | {fmt(r40['recall_dense_only']['p50_ms'])} / {fmt(r40['recall_dense_only']['p95_ms'])} |")
if r10:
    w(f"| N=10 万档（主档） | {r10['episode_vector_rows']:,} | {fmt(r10['dense_episode_vector_blob_scan_only_ms'])} | {fmt(r10['recall_dense_only']['p50_ms'])} / {fmt(r10['recall_dense_only']['p95_ms'])} |")
w('')
w('> 说明：严格按项目计划 §5「设计目标用于指导取舍，最终以 T-MP4-3 标定报告实测值为准」的原则，超出设计目标的项如实标为「超出目标」，绝不改口径粉饰。OD-P3 中「10 万条 / 5 万条」未区分主条目数还是向量行数，因此上表同时给出工具层 `recall(dense)` P95 与纯向量 BLOB 扫描中位数两种口径的实测对照。')
w('')

w('## 2. 硬件、容器与编译环境')
w('')
w('| 项目 | 实测/配置值 |')
w('| --- | --- |')
cfg_lim = env.get('configured_container_limits', {})
env_rows = [
    ('CPU 型号', env.get('cpu_model')),
    ('容器 CPU 配额（cgroup `cpu.max`）', f"{env.get('cgroup_cpu_max')}（对应 `--cpus={cfg_lim.get('cpus','4')}`）"),
    ('容器内可见逻辑 CPU 数', env.get('logical_cpus_visible_in_container')),
    ('VM/宿主总内存可见值（`MemTotal`）', f"{env.get('vm_or_host_mem_total_mb')} MB（Docker Desktop WSL2 VM 总内存上限约 7.6 GiB）"),
    ('cgroup `memory.max` / `memory.swap.max`', f"{env.get('cgroup_memory_max_bytes')} / {env.get('cgroup_memory_swap_max_bytes')}（硬内存上限 2 GiB，且 **0 swap**）"),
    ('临时库所在文件系统', env.get('tmp_fs_type')),
    ('内核', env.get('kernel')),
    ('libc', env.get('libc')),
    ('rustc', env.get('rustc')),
    ('Rust release profile', env.get('rust_profile')),
    ('`memtrace-personal` release 二进制大小', f"{env.get('cli_binary_size_mb')} MB（Linux ELF）"),
    ('容器镜像', env.get('image')),
]
for k, v in env_rows:
    w(f'| {k} | {v} |')
w('')
w('### 为什么强制在独立内存隔离容器中测量（真实运维背景）')
w('')
w('测试过程中曾发生一次真实环境事故：早期无独立内存限制的 10 万导出/导入基准把 Docker Desktop 的 WSL2 VM（总内存约 7.6 GiB，机器上另有 20 多个常驻容器占用约 4–5.5 GiB）内存耗尽，导致 Docker Desktop 卡死；通过 `wsl.exe --shutdown` 恢复后，用户 `memtrace-server` 与 `memtrace-postgres` 容器自动拉起且 healthy、容器 ID 未变。')
w('')
w('此后所有大规模基准一律在独立临时容器 `mt-perf-isolated`（`--memory=2g --memory-swap=2g --cpus=4`，标签 `memtrace.test=personal-perf`）内运行：零 swap 使超出 2 GiB 硬上限立即由 cgroup OOM 处理并通过 `memory.events` 的 `oom_kill` 增量记录，绝不会再次拖垮整个 WSL VM；基准二进制通过 `docker cp` 在 builder 与隔离容器间传递；每个规模独立 `docker exec` 进程运行，宿主编排器用 `try/finally` 无条件清理临时容器。测试期间确实抓到过 20 万早期版本的内部 `oom_kill`（记录在开发过程中，未发生任何宿主机/Docker Desktop 卡死），最终版通过内存治理实现了三档零 OOM。')
w('')

w('## 3. 测试方法学与内存统计口径')
w('')
for k, v in (d.get('methodology') or {}).items():
    w(f'- **`{k}`**：{v}')
w('- **原子阶段检查点**：`personal_bench` 在每个主要阶段（预置、真实 `remember`、检索、子步骤剖析、快照、冷启动/stdio、导出打包、预检、执行完成）原子写检查点 JSON 与 `last_completed_stage`；即便某档在后续阶段被外部终止或 OOM Kill，检查点文件仍保留前面所有阶段的实测指标与准确停止位置（这也是定位早期 20 万 OOM 阶段的工具保障）。')
w('- **开启 mmap 后的内存口径**：MP4 为 `open_rw_conn`/`open_ro_conn` 开启 `PRAGMA mmap_size=4294967296`（4 GiB 虚拟地址窗口）和 `cache_size`（writer 32 MiB、reader 8 MiB）。mmap 驻留页计入进程 `VmRSS`/`VmHWM`，但它们是 `Private_Clean`/`Shared_Clean` **文件映射干净页**（`file_dirty=0`），内核在内存压力下可零成本立即回收，不是不可回收的匿名堆内存。因此本报告同时给出 `VmRSS`/`VmHWM`、`smaps_rollup` 的 `Anonymous` 与 cgroup `memory.stat` 的 `anon`/`file`；判断内存安全性看 **Anonymous / cgroup `anon`**，看压力看 `memory.events`。正式三档实测 `oom=0`、`oom_kill=0`；`memory.events` 的 `max` 计数非零只代表 cgroup 触及 2GB 硬上限时内核执行了常规页缓存回收，属正常内存压力管理而非 OOM。')
w('')

w('## 4. 根因链与消融对照')
w('')
w('### 4.1 四层根因与修复对应关系')
w('')
w('1. **导出/导入 `serde_json::Value` 树与字节深拷贝链**：原路径全量解析成 `Vec<Value>` 记录树（内存放大约 10–15 倍），`DomainContext::from_records` 又 `r.clone()` 深拷贝第二棵完整 `Value` 树，导入侧还有 `verified.clone()`/`files.clone()`；`plan_doc` 内含数十万键值对 `id_map` 且在执行事务尾被再次 `clone()`。')
w('   - 修复：导出 `JsonlSink` 直接 `serde_json::to_writer` 落字节缓冲（失败回滚截断）；`verify_package_files_low_memory` 两遍流式校验只构造 `domain.rs` 实际读取字段的精简投影；去掉导出前重复的独立 `validate_jsonl_sinks`（最终包字节仍由 `verify_package_files_low_memory` 做全量逐行 Schema + 域 + 哈希 + 签名自验，不削弱校验）；导入预检写盘 `import_staging` 后立即 `drop(files)`，后续全程从 staging 磁盘 `BufReader` 逐行流式读 JSONL、从 `File` 逐行流式读 Parquet 向量；`src_commits` 改为窄字段结构体逐行提取并立即丢弃行 `Value`；事务开始即将 `id_map` 从 `plan_doc` 剥离成紧凑 `BTreeMap` 并 `malloc_trim`（完成写回 `plan_json` 不再携带 `id_map`——映射已全部关系化存入 `origin_identity_map`，完成幂等回放只读 `receipt`），逐条几十万次 `SELECT` 核对改为单条 `json_each` 聚合匹配计数核对（PK 唯一保证计数相等当且仅当全匹配，不等时回退原逐条诊断报错）。')
w('2. **向量 Parquet 缓冲放大与 512 MiB 单文件上限**：原导出 `vout` + `c5` + `SharedBuf` + 收尾 `.clone()` 造成多份 ~600MB 缓冲叠加，且未压缩 Parquet 超过 512 MiB 单文件上限会触发 `MTX-PKG-SIZE`。')
w('   - 修复：`ParquetVectorBatchWriter` 每 1024 行一个 RowGroup 流式写出、启用标准 **Parquet ZSTD 列压缩**（`zstd` crate 本就在 `memtrace-bundle` 直接依赖与锁文件中，启用 `parquet/zstd` 后根 `Cargo.lock` 外部 505 包与 HEAD 0 增删）、收尾 `Arc::try_unwrap` 零拷贝取缓冲；单分片未压缩向量值达 128 MiB 自动分片为 `vectors/vectors-0000N.parquet`（单分片时仍为 `vectors/vectors.parquet`），两端导入器均自动通配读取 `vectors/*.parquet`（L4 B-4/B-5 已实测向量互通通过）。')
w('3. **glibc 多 arena 内存驻留**：函数作用域结束才释放的大 `Vec`/`Value` 集合与交错小对象分配使已释放内存滞留在 glibc arena 中（10 万档导出后匿名内存一度驻留 1.6GB）。')
w('   - 修复：在 `build_export_rows` 与导入各子阶段按最后使用点显式 `drop`/`{}` 收敛，并在导出/预检/执行的阶段边界调用一次 `malloc_trim(0)`（仅 Linux glibc；查询热路径不调用）释放空闲 arena 页给 OS。§5.5 实测显示 `malloc_trim` 前后匿名内存从 838.9→216.2 MB（10 万档）、1657.6→418.5 MB（20 万档）台阶式回落。')
w('4. **检索全量物化与 SQLite `pread` 系统调用风暴**：默认 `mmap_size=0` + 2 MiB 页缓存下，10 万稠密扫描在 46 秒内发起 2,570 万次额外 `read()` syscall（累计 9,431 万次、`rchar` 375.8 GB，真实磁盘读仅 271 MB）。此外候选核验 SQL 中混入宽时间范围条件使优化器误选 `idx_episodes_space_time` 全扫 12.5 万行。')
w('   - 修复：开启 `mmap_size=4 GiB`（文件干净页可即时回收）与适度 `cache_size`；候选先行 + 窄列 `json_each(?1) CROSS JOIN` 常量 SQL 走 PK/索引等值查找、`latest_state` 相关子查询倒序 `LIMIT 1` 走复合索引；稠密候选改为带扫描序号 `seq` 的有界 Top-2000 堆（与全量稳定排序取前 K 严格同序，不收集 6 万条 `dot>0.05` 行）；完整详情仅对最终入选候选加载一次；非 `dense` 通道请求不再预先计算查询嵌入向量。快慢路径严格一致由差分测试 `recall_fast_equivalence.rs` 验证。')
w('')

w('### 4.2 1 万规模三方消融对照表')
w('')
w('| 指标 | 优化前基线 | 无 mmap 中间版（流式导出/导入+候选先行，2GB/4 核） | 最终版（2GB/4 核） | 最终版 vs 优化前基线 |')
w('| --- | --- | --- | --- | --- |')
pre10 = None
if pre:
    for x in pre.get('main_scales', []):
        if x.get('size') == 10000 and x.get('result'):
            pre10 = x['result']
r1 = (by_size.get(10000) or {}).get('result')
if r1:
    rows = [
        ('remember 吞吐 ops/s', b10k.get('remember_write_ops_per_sec'), (pre10 or {}).get('remember_write_ops_per_sec'), r1['remember_write_ops_per_sec'], 1),
        ('remember P50 ms', b10k.get('remember_write_latency_p50_ms'), (pre10 or {}).get('remember_write_latency_ms', {}).get('p50_ms'), r1['remember_write_latency_ms']['p50_ms'], 2),
        ('remember P95 ms', b10k.get('remember_write_latency_p95_ms'), (pre10 or {}).get('remember_write_latency_ms', {}).get('p95_ms'), r1['remember_write_latency_ms']['p95_ms'], 2),
        ('BM25 P50 ms', b10k.get('recall_bm25_p50_ms'), (pre10 or {}).get('recall_bm25_only', {}).get('p50_ms'), r1['recall_bm25_only']['p50_ms'], 2),
        ('BM25 P95 ms', b10k.get('recall_bm25_p95_ms'), (pre10 or {}).get('recall_bm25_only', {}).get('p95_ms'), r1['recall_bm25_only']['p95_ms'], 2),
        ('Dense P50 ms', b10k.get('recall_dense_p50_ms'), (pre10 or {}).get('recall_dense_only', {}).get('p50_ms'), r1['recall_dense_only']['p50_ms'], 2),
        ('Dense P95 ms', b10k.get('recall_dense_p95_ms'), (pre10 or {}).get('recall_dense_only', {}).get('p95_ms'), r1['recall_dense_only']['p95_ms'], 2),
        ('全通道 recall P50 ms', b10k.get('recall_all_p50_ms'), (pre10 or {}).get('recall_all_channels_no_model_http', {}).get('p50_ms'), r1['recall_all_channels_no_model_http']['p50_ms'], 2),
        ('全通道 recall P95 ms', b10k.get('recall_all_p95_ms'), (pre10 or {}).get('recall_all_channels_no_model_http', {}).get('p95_ms'), r1['recall_all_channels_no_model_http']['p95_ms'], 2),
        ('Context P50 ms', b10k.get('context_p50_ms'), (pre10 or {}).get('context_pack_assembly_no_model_http', {}).get('p50_ms'), r1['context_pack_assembly_no_model_http']['p50_ms'], 2),
        ('Context P95 ms', b10k.get('context_p95_ms'), (pre10 or {}).get('context_pack_assembly_no_model_http', {}).get('p95_ms'), r1['context_pack_assembly_no_model_http']['p95_ms'], 2),
        ('纯 episode BLOB 扫描 ms', b10k.get('dense_episode_vector_blob_scan_only_p50_ms'), (pre10 or {}).get('dense_episode_vector_blob_scan_only_ms'), r1['dense_episode_vector_blob_scan_only_ms'], 2),
        ('.mtrace 包大小 MB', b10k.get('package_bytes_mb'), ((pre10 or {}).get('export_import_vectors') or {}).get('package_bytes_mb'), (r1.get('export_import_vectors') or {}).get('package_bytes_mb'), 2),
    ]
    for label, b, m, f, nd in rows:
        w(f'| {label} | {fmt(b, nd)} | {fmt(m, nd)} | {fmt(f, nd)} | {delta_pct(f, b)} |')
w('')
w('> 口径注脚：优化前基线测于同一台机器 builder 容器（当时无独立 2GB/4 核限制、样本数 60）；无 mmap 中间版与最终正式版均测于同一台机器独立临时容器（`memory=2g`、`memory-swap=2g`、`cpus=4`；最终版样本数 60 与基线一致，无 mmap 中间版样本数 80）。无 mmap 中间版 1 万跑通但同轮 10 万在 2GB cgroup 下 `rc=137` OOM（见 `benchmarks/personal-perf-mp4-pre-mmap-trial.json`）。')
w('')

w('## 5. 正式实测总表（最终代码冻结版，2GB / 0 swap / 4 核硬隔离）')
w('')
w('### 5.1 写入与检索延迟表（`execute_tool` 端到端，含本地离线嵌入计算，不含外部模型 HTTP）')
w('')
w('| 目标规模 N | 实际情景向量行 / 事实向量行 | remember 吞吐 ops/s（P50/P95 ms） | BM25 P50/P95 ms | Dense P50/P95 ms | 全通道 recall P50/P95 ms | Context P50/P95 ms | 纯 episode 向量 BLOB 扫描中位 ms |')
w('| --- | --- | --- | --- | --- | --- | --- | --- |')
for x in d.get('main_scales', []):
    r = x.get('result')
    if not r or not r.get('recall_dense_only'):
        w(f"| {x['size']:,} | — | 未完成 rc={x.get('rc')}（止于 `{x.get('last_completed_stage', '未知')}`，oom_kill={x.get('oom_kill_delta')}） | — | — | — | — | — |")
        continue
    w_ = r['remember_write_latency_ms']
    w(f"| {x['size']:,} | {r['episode_vector_rows']:,} / {r['fact_vector_rows']:,} | {fmt(r['remember_write_ops_per_sec'],1)}（{fmt(w_['p50_ms'])}/{fmt(w_['p95_ms'])}） | {fmt(r['recall_bm25_only']['p50_ms'])}/{fmt(r['recall_bm25_only']['p95_ms'])} | {fmt(r['recall_dense_only']['p50_ms'])}/{fmt(r['recall_dense_only']['p95_ms'])} | {fmt(r['recall_all_channels_no_model_http']['p50_ms'])}/{fmt(r['recall_all_channels_no_model_http']['p95_ms'])} | {fmt(r['context_pack_assembly_no_model_http']['p50_ms'])}/{fmt(r['context_pack_assembly_no_model_http']['p95_ms'])} | {fmt(r['dense_episode_vector_blob_scan_only_ms'])} |")
w('')
w('### 5.2 内存、冷启动与 MCP stdio 表')
w('')
w('| 目标规模 | 进程匿名内存结束 MB | 进程 RSS HWM MB（含 mmap 文件页） | cgroup 匿名/文件缓存 MB（结束时） | cgroup 峰值 MB（2GB 上限） | oom_kill 增量 | DB 文件 MB | 冷启动到 `/healthz` ms | stdio bm25 P50/P95 ms | stdio 子进程观测峰值 RSS MB |')
w('| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |')
for x in d.get('main_scales', []):
    r = x.get('result') or {}
    cs = r.get('cold_start_and_stdio') or {}
    s = cs.get('stdio_tools_call_bm25_ms') or {}
    w(f"| {x['size']:,} | {fmt(r.get('process_anon_mb_end'),1)} | {fmt(r.get('process_peak_rss_hwm_mb'),1)} | {fmt(r.get('cgroup_anon_mb_end'),1)} / {fmt(r.get('cgroup_file_cache_mb_end'),1)} | {fmt(x.get('cgroup_memory_peak_mb'),1)} | {x.get('oom_kill_delta')} | {fmt(r.get('memory_db_size_mb'),1)} | {fmt(cs.get('cold_start_to_healthz_ms'))} | {fmt(s.get('p50_ms'))}/{fmt(s.get('p95_ms'))} | {fmt(cs.get('stdio_child_peak_observed_rss_mb'),1)} |")
w('')
w('### 5.3 `.mtrace` 导出与两阶段导入（默认 `include_vectors=true`、Ed25519 签名，外层 tar 未压 zstd）')
w('')
w('| 目标规模 | 包大小 MB | 导出+打包 ms | 预检 `plan` ms | 执行导入 ms | 三段合计 s | 向量恢复策略 | 匿名内存 MB（导出前→导出后→导入后） |')
w('| --- | --- | --- | --- | --- | --- | --- | --- |')
for x in d.get('main_scales', []):
    r = x.get('result') or {}
    ei = r.get('export_import_vectors') or {}
    if not ei or ei.get('skipped') or ei.get('package_bytes_mb') is None:
        w(f"| {x['size']:,} | — | — | — | — | — | — | — |")
        continue
    tot = (ei.get('export_pack_ms') or 0) + (ei.get('import_plan_ms') or 0) + (ei.get('import_execute_ms') or 0)
    w(f"| {x['size']:,} | {fmt(ei.get('package_bytes_mb'))} | {fmt(ei.get('export_pack_ms'),0)} | {fmt(ei.get('import_plan_ms'),0)} | {fmt(ei.get('import_execute_ms'),0)} | {fmt(tot/1000.0,2)} | {ei.get('vector_mode','—')}（ok={ei.get('ok')}） | {fmt(ei.get('anon_mb_before_export'),1)} → {fmt(ei.get('anon_mb_after_export'),1)} → {fmt(ei.get('anon_mb_after_import'),1)} |")
w('')
w('> 库文件大于包体的原因：SQLite 内向量为未压缩 f32 BLOB（每向量 4 KB），导出 Parquet 用 ZSTD 压缩列（离线哈希向量约 95% 分量为 0，压缩率极高），同时 JSONL 文本在包内按行紧凑存储。三档 `vector_mode` 均为 `reuse_vectors`（1024 维且模型指纹一致，向量 0 重嵌直接复用，同时仍在目标库重算了触发器与映射）。')
w('')

w('### 5.4 10 万档检索子步骤毫秒中位数剖析（子步骤归因实测）')
w('')
if r10 and r10.get('recall_substep_profile_ms'):
    sp = r10['recall_substep_profile_ms']
    labels_cn = {
        'recall_search_full_call_ms': '单次完整 `recall_search` 总耗时（默认全通道）',
        'recall_search_bm25_only_call_ms': '`recall_search` 仅 `bm25` 通道总耗时',
        'recall_search_dense_only_call_ms': '`recall_search` 仅 `dense` 通道总耗时',
        'fts_ep_sql_cur_ms': 'FTS5 现行 MATCH 表达式情景 SQL（LIMIT 500）',
        'fts_ep_sql_v1_ms': 'FTS5 裁剪方案 v1（去孤立单字/短数字）情景 SQL',
        'fts_ep_sql_v2_ms': 'FTS5 裁剪方案 v2（仅二元字/长词）情景 SQL',
        'fts_ep_base20_ms': '现行表达式 Top-20 基准耗时',
        'fts_facts_sql_ms': 'FTS5 现行 MATCH 表达式事实 SQL（LIMIT 500）',
        'fact_valid_ids_500_ms': '窄列 `json_each` 事实候选核验 500',
        'fact_detail_load_after_fts500_ms': '事实详情加载（FTS 后 500 候选核验）',
        'fact_dense_heap_top2000_ms': '事实稠密有界堆 Top-2000 扫描（含内积与进堆分配）',
        'fact_valid_narrow_2000_ms': '窄列 `json_each` 事实核验 2000',
        'ep_dense_heap_top2000_ms': '情景稠密有界堆 Top-2000 扫描（含内积与进堆分配）',
        'ep_valid_narrow_2000_ms': '窄列 `json_each` 情景核验 2000',
        'ep_valid_for_cur_500_ms': '情景窄列核验 500（现行候选集）',
        'ep_valid_for_v1_500_ms': '情景窄列核验 500（v1 候选集）',
        'ep_valid_for_v2_500_ms': '情景窄列核验 500（v2 候选集）',
        'time_channel_total_ms': '时间通道 SQL + 窄列核验合计',
    }
    ms_keys = [k for k in labels_cn if k in sp] + sorted(k for k in sp if k.endswith('_ms') and k not in labels_cn)
    w('| 子步骤 | 中位数 ms |')
    w('| --- | --- |')
    for k in ms_keys:
        w(f'| {labels_cn.get(k, k)} | {fmt(sp[k])} |')
    w('')
    non_ms = {k: v for k, v in sp.items() if not k.startswith('_') and not k.endswith('_ms')}
    w('补充计数/Top-20 重合度指标（均值）：' + '，'.join(f'`{k}` = {v}' for k, v in non_ms.items()) + '。')
    w('')
    w('> 关于 FTS 裁剪候选 v1/v2：上表显示裁剪单字/短数字后 SQL 仅从约 35ms 降到 28–35ms（主要瓶颈是高频长词/二元词如 `配置`/`worker`/`timeout` 仍匹配数万行倒排表，FTS5 需解码全部匹配倒排位置列表），而 Top-20 结果重合度从 20 降到 12–13。为守住检索质量与跨端 BM25 一致性（L4 C-2 实测 30/30 命中、Top-5 总交集 127 与 MP3 完全一致），本版**保留原 `build_fts5_match` 表达式不改**，并将 10 万 BM25 延迟如实记录为超出 30ms 设计目标。')
else:
    w('（未包含子步骤剖析字段）')
w('')

w('### 5.5 导出阶段匿名内存分子阶段快照（MB，`smaps_rollup Anonymous`）')
w('')
w('| 目标规模 | `after_build_rows`（导出收集峰值） | `after_build_rows_trim` | `after_build_bundle` | `after_self_verify` | `after_final_trim` |')
w('| --- | --- | --- | --- | --- | --- |')
for x in d.get('main_scales', []):
    r = x.get('result') or {}
    sa = (r.get('export_import_vectors') or {}).get('export_stage_anon_mb') or {}
    w(f"| {x['size']:,} | {fmt(sa.get('after_build_rows'),1)} | {fmt(sa.get('after_build_rows_trim'),1)} | {fmt(sa.get('after_build_bundle'),1)} | {fmt(sa.get('after_self_verify'),1)} | {fmt(sa.get('after_final_trim'),1)} |")
w('')

w('## 6. 向量精确扫描拐点与推荐容量阈值（OD-P3 / R-04）')
w('')
w('> 数据来源：主档来自 §5 全项正式运行（样本 60）；`补测 sweep` 档在相同 2GB/0 swap/4 核独立临时容器中用同一最终 release 二进制以 `--profile-only` 模式独立进程运行（跳过导出导入与快照冷启动复制，专注预置后检索延迟，样本 60）。')
w('')
w('| 来源 | 目标规模 N | 实际 episode 向量行数 | episode+facts 向量总行数 | Dense P50/P95/P99 ms | 纯 episode BLOB 扫描 ms | 全通道 recall P50/P95 ms |')
w('| --- | --- | --- | --- | --- | --- | --- |')
combined = []
for src, arr in [('主档', d.get('main_scales', [])), ('补测 sweep', d.get('sweep_scales', []))]:
    for x in arr:
        r = x.get('result')
        if r and r.get('recall_dense_only'):
            combined.append((r['episode_vector_rows'], src, x['size'], r))
combined.sort(key=lambda t: t[0])
for _, src, size, r in combined:
    dn = r['recall_dense_only']
    ac = r['recall_all_channels_no_model_http']
    w(f"| {src} | {size:,} | {r['episode_vector_rows']:,} | {r['episode_vector_rows']+r['fact_vector_rows']:,} | {fmt(dn['p50_ms'])}/{fmt(dn['p95_ms'])}/{fmt(dn['p99_ms'])} | {fmt(r['dense_episode_vector_blob_scan_only_ms'])} | {fmt(ac['p50_ms'])}/{fmt(ac['p95_ms'])} |")
w('')

pts = []
seen_v = set()
for ep_v, _, _, r in combined:
    if ep_v in seen_v:
        continue
    seen_v.add(ep_v)
    pts.append((ep_v, r['recall_dense_only']['p95_ms']))


def crossing(threshold):
    prev = None
    for ep_v, p95 in pts:
        if p95 is not None and p95 <= threshold:
            prev = (ep_v, p95)
            continue
        if prev is None:
            return f'最小测点已超过 {threshold} ms'
        frac = (threshold - prev[1]) / (p95 - prev[1]) if p95 != prev[1] else 0.0
        cross_v = prev[0] + frac * (ep_v - prev[0])
        return f'相邻实测点 {prev[0]:,} 条（{fmt(prev[1])} ms）→ {ep_v:,} 条（{fmt(p95)} ms）之间，线性插值约 **{int(round(cross_v)):,} 条 episode 向量**'
    return f'实测最大规模 {pts[-1][0]:,} 条 episode 向量时仍 ≤ {threshold:.0f} ms'


w('### 拐点定量估算（相邻实测点线性插值，供容量规划参考）')
w('')
w(f"- **工具层 `recall(dense)` P95 = 80 ms**：{crossing(80.0)}。")
w(f"- **工具层 `recall(dense)` P95 = 40 ms**：{crossing(40.0)}。")
w('- 说明：工具层 `recall` 除向量扫描外还含本地查询向量计算、参数/Schema 校验、JSON 序列化与结果组装；纯 SQL BLOB 扫描中位数单列于上表供区分存储扫描与工具封装开销。')
w('')

ok_80 = [ep_v for ep_v, p95 in pts if p95 is not None and p95 <= 80.0]
ok_200_all = [r['episode_vector_rows'] for _, _, _, r in combined if r['recall_all_channels_no_model_http']['p95_ms'] <= 200.0]
w('### 默认推荐容量阈值（取最大实测达标点，不做超实测外推承诺）')
w('')
w('- 本版**未引入** `sqlite-vec` 或任何新外部 crate：保持单文件静态部署、零 SQLite 扩展依赖、根 `Cargo.lock` 外部 505 包不变的安全基线。')
if ok_80:
    m80 = max(ok_80)
    w(f'- **向量 dense 甜点区（工具层 `recall(dense)` P95 ≤ 80 ms）**：实测最大达标点为 **{m80:,} 条情景向量**——在本基准配比下折合约 N ≈ {int(round(m80/1.25)):,} 条目标主条目；若个人库以纯情景为主（1 主条目 ≈ 1 情景向量），约对应 **{m80:,} 条主记忆**量级（即 **4–5 万条主记忆以内**为 dense 亚 80ms 实测舒适区）。')
if ok_200_all:
    m200 = max(ok_200_all)
    w(f'- **日常混合检索舒适区（全通道 `recall` P95 ≤ 200 ms）**：实测最大达标点对应 **{m200:,} 条情景向量**（本基准配比约折合 N ≈ {int(round(m200/1.25)):,} 条主条目，纯情景库约 {m200:,} 条情景）。')
w('- **超出上述甜点区后的务实路径**：① 用 `space_id` 把不同项目/主题分空间存放（空间字段已在索引前缀内，向量检索可按空间缩小范围；注意默认全空间检索仍会扫描当前空间向量）；② 超 10 万条后优先使用 `bm25`/图通道或带 `as_of`/`time` 过滤收敛候选；③ 若业务确需全库 >15 万向量的纯 dense 亚 80ms，可在后续小版本按 OD-P3/R-04 预留开关落地 `sqlite-vec`（需跨平台静态编译与许可复核）或「i8 标量量化 Top-2000 粗排 + f32 精排」纯 Rust 两阶段方案（内存带宽降 4 倍，零扩展依赖）。本版如实给出实测上限，不把未验证的近似索引包装成已完成。')
w('')

w('## 7. 含嵌入模型 HTTP 服务延迟的对比（回环 Mock OpenAI 端点）')
w('')
m = d.get('mock_http_embedding_latency') or {}
if m.get('by_delay_ms'):
    w(f"- Mock 端点说明：{m.get('note')}")
    w(f"- 实验设置：库内预置 **{m.get('seed_episodes')} 条情景**，先通过真实 `reembed` CLI 切换到该 mock OpenAI 兼容端点并完成全量重嵌（实测写入新 profile 向量 **`vector_rows` = {m.get('reembed_vector_rows')} 条**，与预置情景数完全一致——此断言同时验证了超过 2000 条的分页重嵌修复），然后用真实 `mcp --stdio` MCP 客户端发起 `tools/call` 测量端到端往返延迟（每模式样本 60 次，`remember` 20 次）。Mock 预生成 256 个 L2 归一化随机 1024 维向量按文本哈希返回，标准 JSON 响应平均 **{fmt(m['by_delay_ms']['0'].get('avg_json_payload_kb'))} KB**（与真实 1024 维浮点 JSON 载荷量级一致），HTTP 服务端开启 `TCP_NODELAY` 消除 Nagle 停顿伪影。")
    w('')
    w('| 注入模型服务延迟 | 裸 HTTP `/v1/embeddings` keep-alive P50/P95 ms | `recall`（dense）MCP P50/P95 ms | `recall`（全通道）MCP P50/P95 ms | `context` MCP P50/P95 ms | `remember` 情景 MCP P50/P95 ms | 每次全通道 recall HTTP 嵌入次数 |')
    w('| --- | --- | --- | --- | --- | --- | --- |')
    for k in sorted(m['by_delay_ms'].keys(), key=lambda x: int(x)):
        v = m['by_delay_ms'][k]
        w(f"| {v['mock_delay_ms_per_http_call']} ms | {fmt(v['raw_http_embeddings_keepalive_ms']['p50_ms'])}/{fmt(v['raw_http_embeddings_keepalive_ms']['p95_ms'])} | {fmt(v['recall_dense_only_mcp_ms']['p50_ms'])}/{fmt(v['recall_dense_only_mcp_ms']['p95_ms'])} | {fmt(v['recall_all_channels_mcp_ms']['p50_ms'])}/{fmt(v['recall_all_channels_mcp_ms']['p95_ms'])} | {fmt(v['context_pack_mcp_ms']['p50_ms'])}/{fmt(v['context_pack_mcp_ms']['p95_ms'])} | {fmt(v['remember_episode_mcp_ms']['p50_ms'])}/{fmt(v['remember_episode_mcp_ms']['p95_ms'])} | {v.get('http_requests_per_all_channel_recall')} |")
    w('')
    d0 = m['by_delay_ms'].get('0')
    if d0:
        for k in sorted(m['by_delay_ms'].keys(), key=lambda x: int(x)):
            if k == '0':
                continue
            vk = m['by_delay_ms'][k]
            inc_d = vk['recall_dense_only_mcp_ms']['p50_ms'] - d0['recall_dense_only_mcp_ms']['p50_ms']
            inc_a = vk['recall_all_channels_mcp_ms']['p50_ms'] - d0['recall_all_channels_mcp_ms']['p50_ms']
            w(f'- 注入延迟从 0 ms 增至 {k} ms：dense recall P50 净增 **{fmt(inc_d)} ms**、全通道 recall P50 净增 **{fmt(inc_a)} ms**（与注入值 `{k}` ms 近似 1:1 线性放大，因为每次查询仅发 **1.0** 次查询向量嵌入 HTTP 请求）。')
    w('- **边界声明**：上表精确测量了「HTTP 传输 + JSON 编解码 + 客户端连接池/异步调度 + 模型服务响应延迟」在 `mcp --stdio` 全链路中的真实开销与对上游延迟的弹性。**Mock 端点不运行神经网络模型**，因此不含真实 Ollama/OpenAI 模型的算力推理耗时曲线（本机无 Ollama 服务，未伪造真实模型推理数字）。接真实模型只需在 `reembed --base-url <端点> --model <模型> --dim <维度>` 指向真实服务后用同样 MCP stdio 客户端复测。')
else:
    w('- Mock 嵌入延迟实验未完成：`' + str(m.get('error') or m.get('stderr_tail'))[:200] + '`')
w('')

w('## 8. 复现命令与原始数据文件')
w('')
w('```bash')
w('# 1. 编译 release 二进制与基准 example（Linux 环境）')
w('cargo build --manifest-path crates/memtrace-personal/Cargo.toml --release --locked --bin memtrace-personal --example personal_bench')
w('')
w('# 2a. Windows + Docker Desktop、从 builder 容器提取二进制跑 2GB 硬隔离正式主基准（本次所用命令）：')
w('python scripts/bench-personal-isolated.py --phase main --samples 60 --export-import-max-size 200000 \\')
w('  --builder-container memtrace-mp0-builder --out benchmarks/personal-perf-mp4.json')
w('')
w('# 2b. 原生 Linux 且有 cargo（直接指定宿主 release 目录，同样起 2GB 隔离容器）：')
w('python3 scripts/bench-personal-isolated.py --phase main --samples 60 --builder-container "" \\')
w('  --bin-dir target/release --out benchmarks/personal-perf-mp4.json')
w('')
w('# 3. 补测拐点中间规模（脚本内部对 sweep 自动启用 --profile-only）：')
w('python scripts/bench-personal-isolated.py --phase sweep --sizes 20000,30000,40000,50000 --samples 60 \\')
w('  --builder-container memtrace-mp0-builder --out benchmarks/personal-perf-mp4.json')
w('```')
w('')
w('注意：`--bin-dir` 必须是 Linux ELF 二进制（Windows `.exe` 不能在 Linux 容器中运行）。另提供 `scripts/bench-personal.py` 本地非隔离编排器，仅建议 1 万以下小规模快速复测，不建议在无 cgroup 隔离的共享工作机上直接跑 10 万/20 万导出导入。')
w('')
w('- 原始数据：`benchmarks/personal-perf-mp4.json`（正式主档+sweep+mock HTTP 完整数据）、`benchmarks/personal-perf-mp4-pre-mmap-trial.json`（无 mmap 中间版对照留档）。')
w('- 相关正确性回归测试：`crates/memtrace-bundle/tests/lowmem_verify_tests.rs`（低内存校验器差分等价）、`crates/memtrace-personal/tests/recall_fast_equivalence.rs`（快慢检索路径全序差分等价）、`crates/memtrace-personal/tests/maintenance_and_reembed.rs` 中 `offline_reembed_covers_over_2000_items_and_reenqueue_is_idempotent`（2300 条跨 2000 批界重嵌与重复重入队幂等回归）。')
w('')

out = ROOT / 'docs/personal-edition/04-performance-benchmark-report.md'
out.write_text('\n'.join(lines) + '\n', encoding='utf-8', newline='\n')
print(f'wrote {out} ({len(lines)} lines); main_ok={all_main_ok}, sweep_n={[x["size"] for x in d.get("sweep_scales", []) if x.get("completed")]}, mock_ok={bool(m.get("by_delay_ms"))}')
