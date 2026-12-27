use std::collections::HashMap;

use serde_json::{json, Value};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use memtrace_core::hash::sha_tag;
use memtrace_core::types::ScopeName;

use crate::authz::AuthContext;
use crate::engine::Engine;
use crate::error::{StoreError, SResult};

impl Engine {
    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_context_block(
        &self,
        auth: &AuthContext,
        space_id: Uuid,
        block_id: Option<Uuid>,
        scope: &str,
        session_id: Option<String>,
        label: &str,
        content: &str,
        token_limit: i64,
        pinned: bool,
        write_policy: &str,
        expected_version: Option<i64>,
    ) -> SResult<Value> {
        auth.require_scope(ScopeName::Write)?;
        self.ensure_space_access(auth, space_id, ScopeName::Write).await?;
        if !matches!(scope, "session" | "branch" | "space") {
            return Err(StoreError::invalid_params("context block scope must be session, branch or space"));
        }
        if token_limit <= 0 {
            return Err(StoreError::invalid_params("token_limit must be positive"));
        }

        self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let found_row = if let Some(bid) = block_id {
                    sqlx::query("SELECT block_id, version, write_policy FROM context_blocks WHERE space_id=$1 AND block_id=$2 FOR UPDATE")
                        .bind(space_id).bind(bid).fetch_optional(&mut *conn).await?
                } else {
                    sqlx::query("SELECT block_id, version, write_policy FROM context_blocks WHERE space_id=$1 AND label=$2 AND scope=$3 ORDER BY version DESC LIMIT 1 FOR UPDATE")
                        .bind(space_id).bind(label).bind(scope).fetch_optional(&mut *conn).await?
                };

                let (bid, new_ver) = if let Some(fr) = found_row {
                    let ver: i64 = fr.try_get("version")?;
                    let wp: String = fr.try_get("write_policy")?;
                    if let Some(ev) = expected_version {
                        if ev != ver {
                            return Err(StoreError::version_conflict(format!("context block version mismatch: expected {ev}, actual {ver}")));
                        }
                    }
                    if wp == "owner_only" {
                        let owner: Option<String> = sqlx::query_scalar("SELECT owner_principal_id FROM spaces WHERE space_id=$1")
                            .bind(space_id).fetch_optional(&mut *conn).await?.flatten();
                        if owner.as_deref() != Some(auth.principal_id.as_str()) {
                            return Err(StoreError::scope_denied("context block write_policy is owner_only"));
                        }
                    } else if wp == "consolidator_read_only" && auth.principal_id != "system:worker" && !auth.has_scope(ScopeName::Admin) {
                        return Err(StoreError::scope_denied("context block is consolidator_read_only"));
                    }
                    (fr.try_get::<Uuid, _>("block_id")?, ver + 1)
                } else {
                    (block_id.unwrap_or_else(Uuid::now_v7), 1)
                };

                sqlx::query(
                    "INSERT INTO context_blocks (tenant_id, space_id, block_id, scope, session_id, label, content, token_limit, pinned, write_policy, version, updated_at)
                     VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, clock_timestamp())
                     ON CONFLICT (tenant_id, space_id, block_id) DO UPDATE SET
                       content=EXCLUDED.content, token_limit=EXCLUDED.token_limit, pinned=EXCLUDED.pinned,
                       write_policy=EXCLUDED.write_policy, version=EXCLUDED.version, updated_at=clock_timestamp()",
                )
                .bind(space_id).bind(bid).bind(scope).bind(&session_id).bind(label).bind(content)
                .bind(token_limit as i32).bind(pinned).bind(write_policy).bind(new_ver)
                .execute(&mut *conn).await?;

                Ok(json!({
                    "block_id": bid, "space_id": space_id, "scope": scope, "session_id": session_id,
                    "label": label, "content": content, "token_limit": token_limit, "pinned": pinned,
                    "write_policy": write_policy, "version": new_ver,
                    "updated_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                }))
            
    }).await;
    (tx, res)
})
}).await
    }

    pub async fn list_context_blocks(&self, auth: &AuthContext, space_id: Uuid) -> SResult<Vec<Value>> {
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
        self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let rows = sqlx::query("SELECT block_id, scope, session_id, label, content, token_limit, pinned, write_policy, version, updated_at FROM context_blocks WHERE space_id=$1 ORDER BY pinned DESC, label")
                    .bind(space_id).fetch_all(&mut *conn).await?;
                let mut out = Vec::new();
                for r in rows {
                    let ua: chrono::DateTime<chrono::Utc> = r.try_get("updated_at")?;
                    let mut o = json!({
                        "block_id": r.try_get::<Uuid, _>("block_id")?,
                        "space_id": space_id,
                        "scope": r.try_get::<String, _>("scope")?,
                        "label": r.try_get::<String, _>("label")?,
                        "content": r.try_get::<String, _>("content")?,
                        "token_limit": r.try_get::<i32, _>("token_limit")?,
                        "pinned": r.try_get::<bool, _>("pinned")?,
                        "write_policy": r.try_get::<String, _>("write_policy")?,
                        "version": r.try_get::<i64, _>("version")?,
                        "updated_at": ua.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    });
                    if let Some(sid) = r.try_get::<Option<String>, _>("session_id")? {
                        o["session_id"] = json!(sid);
                    }
                    out.push(o);
                }
                Ok(out)
            
    }).await;
    (tx, res)
})
}).await
    }

    pub async fn create_collection(&self, auth: &AuthContext, space_id: Uuid, parent_id: Option<Uuid>, name: &str, l0: Option<String>, l1: Option<String>) -> SResult<Value> {
        self.ensure_space_access(auth, space_id, ScopeName::Write).await?;
        self.store.run_space_tx(space_id, auth, |mut tx| {

            let l0_c = l0.clone();
            let l1_c = l1.clone();
            let name_c = name.to_string();
            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let cid = Uuid::now_v7();
                sqlx::query("INSERT INTO collections (tenant_id, space_id, collection_id, parent_id, name, l0_abstract, l1_overview, children_digest, summary_version) VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7, 'v1')")
                    .bind(space_id).bind(cid).bind(parent_id).bind(&name_c).bind(&l0_c).bind(&l1_c).bind(sha_tag(name_c.as_bytes())).execute(&mut *conn).await?;
                sqlx::query("INSERT INTO collection_closure (tenant_id, space_id, ancestor_id, descendant_id, depth) VALUES (memtrace_ticket_tenant(), $1, $2, $2, 0)")
                    .bind(space_id).bind(cid).execute(&mut *conn).await?;
                if let Some(pid) = parent_id {
                    sqlx::query(
                        "INSERT INTO collection_closure (tenant_id, space_id, ancestor_id, descendant_id, depth)
                         SELECT memtrace_ticket_tenant(), $1, cc.ancestor_id, $2, cc.depth + 1 FROM collection_closure cc WHERE cc.space_id=$1 AND cc.descendant_id=$3",
                    )
                    .bind(space_id).bind(cid).bind(pid).execute(&mut *conn).await?;
                }
                recompute_dirty_merkle_path(&mut *conn, space_id, cid).await?;
                Ok(json!({"collection_id": cid, "parent_id": parent_id, "name": name_c, "space_id": space_id}))
            
    }).await;
    (tx, res)
})
}).await
    }

    pub async fn link_item_collection(&self, auth: &AuthContext, space_id: Uuid, collection_id: Uuid, item_kind: &str, item_id: Uuid) -> SResult<()> {
        self.ensure_space_access(auth, space_id, ScopeName::Write).await?;
        let ik = item_kind.to_string();
        self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                sqlx::query("INSERT INTO item_collections (tenant_id, space_id, collection_id, item_kind, item_id) VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4) ON CONFLICT DO NOTHING")
                    .bind(space_id).bind(collection_id).bind(&ik).bind(item_id).execute(&mut *conn).await?;
                recompute_dirty_merkle_path(&mut *conn, space_id, collection_id).await?;
                Ok(())
            
    }).await;
    (tx, res)
})
}).await
    }

    pub async fn collection_subtree_items(&self, auth: &AuthContext, space_id: Uuid, collection_id: Uuid) -> SResult<Vec<(String, Uuid)>> {
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
        self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let rows = sqlx::query(
                    "SELECT DISTINCT ic.item_kind, ic.item_id FROM item_collections ic
                     JOIN collection_closure cc ON cc.space_id=ic.space_id AND cc.descendant_id=ic.collection_id
                     WHERE ic.space_id=$1 AND cc.ancestor_id=$2",
                )
                .bind(space_id).bind(collection_id).fetch_all(&mut *conn).await?;
                Ok(rows.into_iter().map(|r| (r.get("item_kind"), r.get("item_id"))).collect())
            
    }).await;
    (tx, res)
})
}).await
    }
}

/// Bottom-up Merkle dirty-path digest recompute: only writes rows whose children_digest changed.
pub async fn recompute_dirty_merkle_path(conn: &mut PgConnection, space_id: Uuid, start_id: Uuid) -> SResult<u32> {
    let mut changed = 0u32;
    let mut current = Some(start_id);
    let mut visited = 0;
    while let Some(cid) = current {
        visited += 1;
        if visited > 256 {
            break;
        }
        let children = sqlx::query(
            "SELECT c.collection_id, c.name, COALESCE(c.children_digest, '') AS cd, COALESCE((SELECT count(*) FROM item_collections ic WHERE ic.space_id=$1 AND ic.collection_id=c.collection_id), 0) AS item_cnt
             FROM collections c WHERE c.space_id=$1 AND c.parent_id=$2 ORDER BY c.collection_id",
        )
        .bind(space_id).bind(cid).fetch_all(&mut *conn).await?;
        let mut canonical = String::new();
        for ch in &children {
            let cid_s: Uuid = ch.try_get("collection_id")?;
            let cd: String = ch.try_get("cd")?;
            let cnt: i64 = ch.try_get("item_cnt")?;
            canonical.push_str(&format!("{}|{}|{}|{}\n", cid_s, ch.try_get::<String, _>("name")?, cd, cnt));
        }
        let items_direct = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM item_collections WHERE space_id=$1 AND collection_id=$2")
            .bind(space_id).bind(cid).fetch_one(&mut *conn).await?;
        canonical.push_str(&format!("direct_items={items_direct}"));
        let digest = sha_tag(canonical.as_bytes());

        let row = sqlx::query("SELECT children_digest, summary_version FROM collections WHERE space_id=$1 AND collection_id=$2")
            .bind(space_id).bind(cid).fetch_one(&mut *conn).await?;
        let old_digest: Option<String> = row.try_get("children_digest")?;
        if old_digest.as_deref() != Some(digest.as_str()) {
            let sv: String = row.try_get::<Option<String>, _>("summary_version")?.unwrap_or_else(|| "v1".into());
            let nums: u32 = sv.trim_start_matches('v').parse().unwrap_or(1);
            sqlx::query("UPDATE collections SET children_digest=$3, summary_version=$4 WHERE space_id=$1 AND collection_id=$2")
                .bind(space_id).bind(cid).bind(&digest).bind(format!("v{}", nums + 1)).execute(&mut *conn).await?;
            changed += 1;
            current = sqlx::query_scalar::<_, Option<Uuid>>("SELECT parent_id FROM collections WHERE space_id=$1 AND collection_id=$2")
                .bind(space_id).bind(cid).fetch_optional(&mut *conn).await?.flatten();
        } else {
            break;
        }
    }
    let _unused: HashMap<u8, u8> = HashMap::new();
    Ok(changed)
}

pub fn _unused_hm() -> HashMap<u8, u8> { HashMap::new() }
