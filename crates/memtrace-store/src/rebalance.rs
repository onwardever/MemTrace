use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{json, Value};
use sqlx::Row;
use uuid::Uuid;

use memtrace_core::types::ScopeName;

use crate::authz::AuthContext;
use crate::engine::Engine;
use crate::error::{StoreError, SResult};
use crate::sharding::ShardRouteInfo;

fn safe_ident(s: &str) -> bool {
    !s.is_empty() && s.len() <= 63 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn order_rows_for_self_fk(rows: Vec<Value>, child_col: &str, parent_col: &str) -> Vec<Value> {
    if rows.len() <= 1 {
        return rows;
    }
    let mut idx_by_pk: HashMap<String, usize> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        if let Some(k) = r.get(child_col).and_then(Value::as_str) {
            idx_by_pk.entry(k.to_string()).or_insert(i);
        }
    }
    let mut state = vec![0u8; rows.len()];
    let mut order = Vec::with_capacity(rows.len());
    fn visit(idx: usize, rows: &[Value], idx_by_pk: &HashMap<String, usize>, state: &mut [u8], order: &mut Vec<usize>, parent_col: &str) {
        if state[idx] != 0 {
            return;
        }
        state[idx] = 1;
        if let Some(pk) = rows[idx].get(parent_col).and_then(Value::as_str) {
            if let Some(&pidx) = idx_by_pk.get(pk) {
                if pidx != idx {
                    visit(pidx, rows, idx_by_pk, state, order, parent_col);
                }
            }
        }
        state[idx] = 2;
        order.push(idx);
    }
    for i in 0..rows.len() {
        visit(i, &rows, &idx_by_pk, &mut state, &mut order, parent_col);
    }
    order.into_iter().map(|i| rows[i].clone()).collect()
}

async fn set_space_routing_state(pool: &sqlx::PgPool, tenant_id: Uuid, space_id: Uuid, state: &str) -> SResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE space_routing SET state=$3, updated_at=clock_timestamp() WHERE tenant_id=$1 AND space_id=$2")
        .bind(tenant_id).bind(space_id).bind(state).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

async fn fetch_db_identity(pool: &sqlx::PgPool) -> SResult<String> {
    let mut tx = pool.begin().await?;
    let v: String = sqlx::query_scalar("SELECT current_database() || '@' || COALESCE(inet_server_addr()::text, 'local') || ':' || COALESCE(inet_server_port(), 0)")
        .fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(v)
}

async fn fetch_table_rows_json(pool: &sqlx::PgPool, table: &str, tenant_id: Uuid, space_id: Uuid) -> SResult<Vec<Value>> {
    let sql = format!("SELECT to_jsonb(x) AS j FROM public.\"{table}\" x WHERE x.tenant_id=$1 AND x.space_id=$2");
    let mut tx = pool.begin().await?;
    let rows = sqlx::query(&sql).bind(tenant_id).bind(space_id).fetch_all(&mut *tx).await?
        .into_iter().map(|r| r.get::<Value, _>("j")).collect::<Vec<Value>>();
    tx.commit().await?;
    Ok(rows)
}

async fn verify_source_rows_on_target(pool: &sqlx::PgPool, table: &str, rows: &[Value], pk_cols: &[String], tenant_id: Uuid, space_id: Uuid) -> SResult<bool> {
    if rows.is_empty() {
        return Ok(true);
    }
    let conds: Vec<String> = pk_cols.iter().map(|c| format!("t.\"{c}\" = r.\"{c}\"")).collect();
    let sql = format!(
        "SELECT COUNT(*)::bigint FROM jsonb_populate_recordset(NULL::public.\"{table}\", $3::jsonb) AS r WHERE EXISTS (SELECT 1 FROM public.\"{table}\" t WHERE {})",
        conds.join(" AND ")
    );
    for chunk in rows.chunks(400) {
        let arr = Value::Array(chunk.to_vec());
        let mut tx = pool.begin().await?;
        let found: i64 = sqlx::query_scalar(&sql).bind(tenant_id).bind(space_id).bind(&arr).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        if found != chunk.len() as i64 {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn un_fence_source(store_admin: &sqlx::PgPool, src_admin: &sqlx::PgPool, tenant_id: Uuid, space_id: Uuid) {
    let _ = set_space_routing_state(src_admin, tenant_id, space_id, "active").await;
    let _ = set_space_routing_state(store_admin, tenant_id, space_id, "active").await;
}

impl Engine {
    pub async fn rebalance_space(&self, auth: &AuthContext, space_id: Uuid, target_shard_group_id: i32) -> SResult<Value> {
        auth.require_scope(ScopeName::Policy)?;
        self.ensure_space_access(auth, space_id, ScopeName::Policy).await?;

        self.store.invalidate_space_pool_cache(space_id);
        let (src_pools, src_is_local) = self.store.resolve_space_pool_set(space_id).await?;

        let grow = sqlx::query("SELECT group_id, rw_host, rw_port, database_name, app_database_url, state FROM shard_groups WHERE group_id=$1")
            .bind(target_shard_group_id).fetch_optional(&self.store.admin_pool).await?
            .ok_or_else(|| StoreError::not_found(format!("shard group {target_shard_group_id} not found in shard_groups")))?;
        let gstate: String = grow.try_get("state")?;
        if gstate == "offline" {
            return Err(StoreError::business("MTX-SHARD-OFFLINE", format!("target shard group {target_shard_group_id} is offline")));
        }
        let tinfo = ShardRouteInfo {
            space_id,
            placement_shard_group: 0,
            shard_group_id: Some(target_shard_group_id),
            rw_host: Some(grow.try_get::<String, _>("rw_host")?),
            rw_port: Some(grow.try_get::<i32, _>("rw_port")?),
            ro_host: None,
            ro_port: None,
            write_epoch: 1,
            region_epoch: 1,
            state: "active".into(),
            shard_state: Some(gstate),
            shard_group_state: None,
            selected_endpoint: "rw".into(),
            consistency: "pool".into(),
            database_name: grow.try_get::<Option<String>, _>("database_name")?,
            app_database_url: grow.try_get::<Option<String>, _>("app_database_url")?,
        };
        let (target_pools, target_is_local) = self.store.pool_sets_for_route_info(&tinfo).await?;

        let src_db_id = fetch_db_identity(&src_pools.admin_pool).await?;
        let tgt_db_id = fetch_db_identity(&target_pools.admin_pool).await?;
        if src_db_id == tgt_db_id {
            return Ok(json!({"space_id": space_id, "status": "already_on_target", "moved": false, "target_shard_group_id": target_shard_group_id}));
        }

        // Space-scoped top-level base/partitioned tables (exclude cross-space mount handles and meta-only ACL grants).
        let trows = sqlx::query(
            "SELECT c.relname FROM pg_class c JOIN pg_attribute a ON a.attrelid=c.oid \
             WHERE c.relnamespace='public'::regnamespace AND c.relkind IN ('r','p') \
               AND a.attname='space_id' AND a.attnum > 0 \
               AND NOT EXISTS (SELECT 1 FROM pg_inherits i WHERE i.inhrelid=c.oid) \
               AND c.relname NOT IN ('mounts', 'space_grants', 'audit_log') \
             ORDER BY c.relname",
        )
        .fetch_all(&self.store.admin_pool).await?;
        let table_names: Vec<String> = trows.iter().map(|r| r.get::<String, _>("relname")).collect();
        let tset: BTreeSet<String> = table_names.iter().cloned().collect();

        // Non-generated insertable columns per table (exclude stored generated columns like valid_during/occurred_during/search_tsv).
        let col_rows = sqlx::query(
            "SELECT c.relname, a.attname, a.attnum FROM pg_class c JOIN pg_attribute a ON a.attrelid=c.oid \
             WHERE c.relnamespace='public'::regnamespace AND a.attnum > 0 AND NOT a.attisdropped AND a.attgenerated = '' AND c.relname = ANY($1) \
             ORDER BY c.relname, a.attnum",
        )
        .bind(&table_names)
        .fetch_all(&self.store.admin_pool).await?;
        let mut insert_cols_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for r in col_rows {
            insert_cols_map.entry(r.get("relname")).or_default().push(r.get("attname"));
        }

        // Primary keys per table for pass-2 deferred FK updates.
        let pk_rows = sqlx::query(
            "SELECT c.relname, a.attname, u.ord::int AS ord \
             FROM pg_class c JOIN pg_index ix ON ix.indrelid=c.oid \
             CROSS JOIN LATERAL unnest(ix.indkey) WITH ORDINALITY u(attnum, ord) \
             JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=u.attnum \
             WHERE c.relnamespace='public'::regnamespace AND ix.indisprimary AND c.relname = ANY($1)",
        )
        .bind(&table_names)
        .fetch_all(&self.store.admin_pool).await?;
        let mut pk_map: BTreeMap<String, Vec<(i32, String)>> = BTreeMap::new();
        for r in pk_rows {
            let t: String = r.get("relname");
            let ord: i32 = r.get("ord");
            let col: String = r.get("attname");
            pk_map.entry(t).or_default().push((ord, col));
        }
        let mut pk_cols: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (t, mut cols) in pk_map {
            cols.sort_by_key(|(o, _)| *o);
            pk_cols.insert(t, cols.into_iter().map(|(_, c)| c).collect());
        }

        // FK edges among copy tables: non-nullable edges constrain table order; edges with nullable referencing columns can be deferred per nullable column.
        let frows = sqlx::query(
            "SELECT con.oid, cl.relname AS child, pl.relname AS parent, \
                    array_agg(a.attname ORDER BY u.ord) AS cols, \
                    array_agg(a.attnotnull ORDER BY u.ord) AS notnulls \
             FROM pg_constraint con \
             JOIN pg_class cl ON cl.oid=con.conrelid JOIN pg_class pl ON pl.oid=con.confrelid \
             CROSS JOIN LATERAL unnest(con.conkey) WITH ORDINALITY u(attnum, ord) \
             JOIN pg_attribute a ON a.attrelid=con.conrelid AND a.attnum=u.attnum \
             WHERE con.contype='f' AND con.connamespace='public'::regnamespace \
             GROUP BY con.oid, cl.relname, pl.relname",
        )
        .fetch_all(&self.store.admin_pool).await?;

        #[derive(Clone)]
        struct FkSpec {
            child: String,
            parent: String,
            nullable_cols: Vec<String>,
        }
        let mut fk_specs: Vec<FkSpec> = Vec::new();
        for fr in frows {
            let child: String = fr.get("child");
            let parent: String = fr.get("parent");
            if child == parent || !tset.contains(&child) || !tset.contains(&parent) {
                continue;
            }
            let cols: Vec<String> = fr.get("cols");
            let notnulls: Vec<bool> = fr.get("notnulls");
            let nullable_cols: Vec<String> = cols.iter().zip(notnulls.iter()).filter(|(_, nn)| !**nn).map(|(c, _)| c.clone()).collect();
            fk_specs.push(FkSpec { child, parent, nullable_cols });
        }

        // Active cross-table edge counts per (child, parent) so individual FK constraints can be deferred minimally.
        let mut deferred_fk_idx: Vec<usize> = Vec::new();
        let mut deferred_active = vec![false; fk_specs.len()];

        // Kahn topological order with minimal cycle-breaking deferral of nullable FK constraints.
        let mut ordered_tables: Vec<String> = Vec::new();
        let mut done_tables: BTreeSet<String> = BTreeSet::new();
        while ordered_tables.len() < table_names.len() {
            let next = table_names.iter().find(|t| {
                if done_tables.contains(*t) {
                    return false;
                }
                // Every active edge (t -> parent) must have parent already done (or be self, excluded).
                for (idx, fk) in fk_specs.iter().enumerate() {
                    if deferred_active[idx] || fk.child != t.as_str() {
                        continue;
                    }
                    if !done_tables.contains(&fk.parent) {
                        return false;
                    }
                }
                true
            });
            if let Some(t) = next {
                done_tables.insert(t.clone());
                ordered_tables.push(t.clone());
                continue;
            }
            // Cycle stalled: build active dependency adjacency over remaining nodes and pick a deferrable edge truly on a cycle (parent can reach child).
            let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
            for (idx, fk) in fk_specs.iter().enumerate() {
                if deferred_active[idx] {
                    continue;
                }
                if done_tables.contains(&fk.child) || done_tables.contains(&fk.parent) {
                    continue;
                }
                adj.entry(fk.child.as_str()).or_default().push(fk.parent.as_str());
            }
            let can_reach = |from_s: &str, to_s: &str| -> bool {
                let mut stack = vec![from_s];
                let mut seen = BTreeSet::new();
                while let Some(cur) = stack.pop() {
                    if cur == to_s {
                        return true;
                    }
                    if !seen.insert(cur) {
                        continue;
                    }
                    if let Some(nexts) = adj.get(cur) {
                        for n in nexts {
                            stack.push(n);
                        }
                    }
                }
                false
            };
            let mut candidate_idx: Option<usize> = None;
            for (idx, fk) in fk_specs.iter().enumerate() {
                if deferred_active[idx] || fk.nullable_cols.is_empty() {
                    continue;
                }
                if done_tables.contains(&fk.child) || done_tables.contains(&fk.parent) {
                    continue;
                }
                if !can_reach(fk.parent.as_str(), fk.child.as_str()) {
                    continue;
                }
                if candidate_idx.map(|cur| (fk.child.clone(), fk.parent.clone()) < (fk_specs[cur].child.clone(), fk_specs[cur].parent.clone())).unwrap_or(true) {
                    candidate_idx = Some(idx);
                }
            }
            match candidate_idx {
                Some(ci) => {
                    deferred_active[ci] = true;
                    deferred_fk_idx.push(ci);
                }
                None => {
                    return Err(StoreError::business("MTX-REBALANCE-TOPO-CYCLE", "unbreakable non-nullable FK cycle among space tables; refusing unsafe copy"));
                }
            }
        }

        // Only columns belonging to the minimal deferred FK constraints are temporarily nulled and restored.
        let mut deferred_cols_map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for ci in &deferred_fk_idx {
            let fk = &fk_specs[*ci];
            deferred_cols_map.entry(fk.child.clone()).or_default().extend(fk.nullable_cols.iter().cloned());
        }

        let mut self_fk_map: BTreeMap<String, (String, String)> = BTreeMap::new();
        // Self-referencing single-column FK pairs for row-level ordering.
        let sfk_rows = sqlx::query(
            "SELECT cl.relname, a1.attname AS ccol, a2.attname AS pcol FROM pg_constraint con \
             JOIN pg_class cl ON cl.oid=con.conrelid \
             JOIN pg_attribute a1 ON a1.attrelid=con.conrelid AND a1.attnum = con.conkey[1] \
             JOIN pg_attribute a2 ON a2.attrelid=con.confrelid AND a2.attnum = con.confkey[1] \
             WHERE con.contype='f' AND con.conrelid = con.confrelid AND cardinality(con.conkey) = 1",
        )
        .fetch_all(&self.store.admin_pool).await?;
        for r in sfk_rows {
            let t: String = r.get("relname");
            if tset.contains(&t) {
                self_fk_map.entry(t).or_insert((r.get("ccol"), r.get("pcol")));
            }
        }

        let tenant_id = auth.tenant_id;

        // Step 1: fence source writes on source shard DB and meta DB before reading snapshot rows.
        set_space_routing_state(&src_pools.admin_pool, tenant_id, space_id, "migrating").await?;
        if let Err(e) = set_space_routing_state(&self.store.admin_pool, tenant_id, space_id, "migrating").await {
            let _ = set_space_routing_state(&src_pools.admin_pool, tenant_id, space_id, "active").await;
            return Err(e);
        }

        type CopyData = (Vec<(String, Vec<Value>)>, BTreeMap<String, Vec<Value>>);
        let copy_result: SResult<CopyData> = async {
            let mut table_data: Vec<(String, Vec<Value>)> = Vec::new();
            let mut original_by_table: BTreeMap<String, Vec<Value>> = BTreeMap::new();
            for t in &ordered_tables {
                let rows = fetch_table_rows_json(&src_pools.admin_pool, t, tenant_id, space_id).await?;
                original_by_table.insert(t.clone(), rows.clone());
                let mut rows_for_insert = if let Some((ccol, pcol)) = self_fk_map.get(t.as_str()) {
                    order_rows_for_self_fk(rows, ccol, pcol)
                } else {
                    rows
                };
                if let Some(dcols) = deferred_cols_map.get(t) {
                    for r in &mut rows_for_insert {
                        for dc in dcols {
                            r[dc.as_str()] = Value::Null;
                        }
                    }
                }
                table_data.push((t.clone(), rows_for_insert));
            }
            Ok((table_data, original_by_table))
        }.await;

        let (table_data, original_by_table) = match copy_result {
            Ok(v) => v,
            Err(e) => {
                un_fence_source(&self.store.admin_pool, &src_pools.admin_pool, tenant_id, space_id).await;
                return Err(e);
            }
        };

        let insert_result: SResult<usize> = async {
            let mut ins_tx = target_pools.admin_pool.begin().await?;
            let mut written = 0usize;
            for (t, rows) in &table_data {
                let cols = insert_cols_map.get(t).cloned().unwrap_or_default();
                if cols.is_empty() {
                    continue;
                }
                let col_list: Vec<String> = cols.iter().map(|c| format!("\"{c}\"")).collect();
                let sel_list: Vec<String> = cols.iter().map(|c| format!("r.\"{c}\"")).collect();
                let sql = format!(
                    "INSERT INTO public.\"{t}\" ({}) SELECT {} FROM jsonb_populate_recordset(NULL::public.\"{t}\", $1::jsonb) AS r ON CONFLICT DO NOTHING",
                    col_list.join(", "),
                    sel_list.join(", ")
                );
                for chunk in rows.chunks(400) {
                    let arr = Value::Array(chunk.to_vec());
                    sqlx::query(&sql).bind(&arr).execute(&mut *ins_tx).await.map_err(|se| {
                        StoreError::business("MTX-REBALANCE-SQL", format!("rebalance insert into table '{t}' batch failed: {se}"))
                    })?;
                }
                written += rows.len();
            }

            // Pass 2: restore deferred nullable FK columns from original source rows matched by primary key.
            for (t, dcols) in &deferred_cols_map {
                let orig_rows = original_by_table.get(t).cloned().unwrap_or_default();
                if orig_rows.is_empty() {
                    continue;
                }
                let pks = pk_cols.get(t).cloned().unwrap_or_else(|| vec!["tenant_id".into(), "space_id".into()]);
                let set_clause: Vec<String> = dcols.iter().map(|c| format!("{c} = r.{c}")).collect();
                let where_clause: Vec<String> = pks.iter().map(|c| format!("s.{c} = r.{c}")).collect();
                let sql = format!(
                    "UPDATE public.\"{t}\" s SET {} FROM jsonb_populate_recordset(NULL::public.\"{t}\", $3::jsonb) r WHERE {} AND s.tenant_id=$1 AND s.space_id=$2",
                    set_clause.join(", "),
                    where_clause.join(" AND ")
                );
                let sarr = Value::Array(orig_rows);
                sqlx::query(&sql).bind(tenant_id).bind(space_id).bind(&sarr).execute(&mut *ins_tx).await?;
            }

            // Sync mutable branch head watermarks on existing target branch rows (never touch immutable revision rows).
            if let Some(brows) = original_by_table.get("branches") {
                if !brows.is_empty() {
                    let barr = Value::Array(brows.clone());
                    sqlx::query(
                        "UPDATE public.branches b SET head_local_seq = r.head_local_seq, head_commit_id = r.head_commit_id, last_commit_at = r.last_commit_at, status = r.status                          FROM jsonb_populate_recordset(NULL::public.branches, $3::jsonb) r                          WHERE b.tenant_id = r.tenant_id AND b.space_id = r.space_id AND b.branch_id = r.branch_id AND b.tenant_id=$1 AND b.space_id=$2",
                    )
                    .bind(tenant_id).bind(space_id).bind(&barr).execute(&mut *ins_tx).await?;
                }
            }

            // Sync sequence watermarks on spaces mirror row so memtrace_next_space_seq continues monotonically.
            if let Some(srows) = original_by_table.get("spaces") {
                if !srows.is_empty() {
                    let sarr = Value::Array(srows.clone());
                    sqlx::query(
                        "UPDATE public.spaces s SET change_seq = GREATEST(s.change_seq, r.change_seq), last_commit_at = COALESCE(r.last_commit_at, s.last_commit_at) \
                         FROM jsonb_populate_recordset(NULL::public.spaces, $3::jsonb) r \
                         WHERE s.tenant_id = r.tenant_id AND s.space_id = r.space_id AND s.tenant_id=$1 AND s.space_id=$2",
                    )
                    .bind(tenant_id).bind(space_id).bind(&sarr).execute(&mut *ins_tx).await?;
                }
            }
            ins_tx.commit().await?;
            Ok(written)
        }.await;

        let rows_copied = match insert_result {
            Ok(n) => n,
            Err(e) => {
                un_fence_source(&self.store.admin_pool, &src_pools.admin_pool, tenant_id, space_id).await;
                return Err(e);
            }
        };

        // Step 3: verify per-table row counts match on source and target before cutover.
        let mut counts_ok = true;
        for (t, _) in &table_data {
            if !safe_ident(t) {
                counts_ok = false;
                break;
            }
            let orig_rows = original_by_table.get(t).cloned().unwrap_or_default();
            let pks = pk_cols.get(t).cloned().unwrap_or_else(|| vec!["tenant_id".into(), "space_id".into()]);
            match verify_source_rows_on_target(&target_pools.admin_pool, t, &orig_rows, &pks, tenant_id, space_id).await {
                Ok(true) => {}
                Ok(false) => {
                    counts_ok = false;
                    tracing::error!(table = %t, "rebalance target missing source primary keys; aborting cutover");
                    break;
                }
                Err(e) => {
                    tracing::error!(table = %t, err = %e.message, "rebalance verification query failed");
                    counts_ok = false;
                    break;
                }
            }
        }
        if !counts_ok {
            un_fence_source(&self.store.admin_pool, &src_pools.admin_pool, tenant_id, space_id).await;
            return Err(StoreError::business("MTX-REBALANCE-COPY-MISMATCH", "row count mismatch between source and target; source remains active, cutover aborted"));
        }

        // Step 4: Atomic cutover on meta DB, target shard state, and source shard write fence.
        let mut mtx = self.store.admin_pool.begin().await?;
        let cur_we: i64 = sqlx::query_scalar("SELECT write_epoch FROM space_routing WHERE tenant_id=$1 AND space_id=$2 FOR UPDATE")
            .bind(tenant_id).bind(space_id).fetch_one(&mut *mtx).await?;
        let new_we = cur_we + 1;
        let new_psg: i32 = sqlx::query_scalar(
            "SELECT (GREATEST( \
                COALESCE((SELECT MAX(placement_shard_group) FROM shard_map WHERE tenant_id=$1), 0), \
                COALESCE((SELECT MAX(placement_shard_group) FROM spaces WHERE tenant_id=$1), 0), 0) + 1)::int",
        )
        .bind(tenant_id).fetch_one(&mut *mtx).await?;
        sqlx::query(
            "INSERT INTO shard_map (tenant_id, placement_shard_group, shard_group_id, write_epoch, state) \
             VALUES ($1, $2, $3, $4, 'active') ON CONFLICT (tenant_id, placement_shard_group) DO UPDATE \
             SET shard_group_id=EXCLUDED.shard_group_id, write_epoch=EXCLUDED.write_epoch, state='active'",
        )
        .bind(tenant_id).bind(new_psg).bind(target_shard_group_id).bind(new_we).execute(&mut *mtx).await?;
        sqlx::query("UPDATE spaces SET placement_shard_group=$3, write_epoch=$4 WHERE tenant_id=$1 AND space_id=$2")
            .bind(tenant_id).bind(space_id).bind(new_psg).bind(new_we).execute(&mut *mtx).await?;
        sqlx::query("UPDATE space_routing SET write_epoch=$3, state='active', updated_at=clock_timestamp() WHERE tenant_id=$1 AND space_id=$2")
            .bind(tenant_id).bind(space_id).bind(new_we).execute(&mut *mtx).await?;
        mtx.commit().await?;

        {
            let mut ttx = target_pools.admin_pool.begin().await?;
            sqlx::query("UPDATE spaces SET placement_shard_group=$3, write_epoch=$4 WHERE tenant_id=$1 AND space_id=$2")
                .bind(tenant_id).bind(space_id).bind(new_psg).bind(new_we).execute(&mut *ttx).await?;
            sqlx::query("UPDATE space_routing SET write_epoch=$3, state='active', updated_at=clock_timestamp() WHERE tenant_id=$1 AND space_id=$2")
                .bind(tenant_id).bind(space_id).bind(new_we).execute(&mut *ttx).await?;
            ttx.commit().await?;
        }
        set_space_routing_state(&src_pools.admin_pool, tenant_id, space_id, "read_only").await?;
        self.store.invalidate_space_pool_cache(space_id);
        self.store.invalidate_all_space_pool_caches();

        Ok(json!({
            "space_id": space_id,
            "status": "completed",
            "moved": true,
            "from_is_local": src_is_local,
            "target_is_local": target_is_local,
            "to_shard_group_id": target_shard_group_id,
            "new_placement_shard_group": new_psg,
            "new_write_epoch": new_we,
            "tables_copied": table_data.len(),
            "rows_copied": rows_copied,
        }))
    }
}

