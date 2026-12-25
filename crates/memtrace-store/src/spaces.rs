use std::collections::HashSet;

use serde_json::{json, Value};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use memtrace_core::hash::{scope_hash, sha_tag};
use memtrace_core::types::ScopeName;

use crate::authz::AuthContext;
use crate::engine::Engine;
use crate::error::{StoreError, SResult};

pub fn default_predicates() -> Vec<(&'static str, &'static str, &'static str, Vec<&'static str>, &'static str)> {
    vec![
        ("lives_in", "entity", "one_per_scope", vec![], "prefer_subject_statement"),
        ("preferred_editor", "entity", "one_per_scope", vec!["environment"], "prefer_subject_statement"),
        ("uses_language", "entity", "many", vec![], "prefer_subject_statement"),
        ("likes", "string", "many", vec![], "prefer_subject_statement"),
        ("dislikes", "string", "many", vec![], "prefer_subject_statement"),
        ("allergic_to", "string", "many", vec![], "prefer_subject_statement"),
        ("allergy_note", "string", "many", vec![], "prefer_subject_statement"),
        ("works_at", "string", "one_per_scope", vec![], "prefer_authoritative_source"),
        ("employed_by", "string", "one_per_scope", vec![], "prefer_authoritative_source"),
        ("job_title", "string", "one_per_scope", vec![], "prefer_authoritative_source"),
        ("nickname", "string", "many", vec![], "prefer_subject_statement"),
        ("lives_in_city", "string", "one_per_scope", vec![], "prefer_subject_statement"),
    ]
}

impl Engine {
    pub async fn create_space(&self, auth: &AuthContext, space_kind: &str, policy_config: &Value) -> SResult<Value> {
        auth.require_scope(ScopeName::Write)?;
        let tenant_id = auth.tenant_id;
        let space_id = Uuid::now_v7();
        let branch_id = Uuid::now_v7();
        let commit_id = Uuid::now_v7();

        let mut tx = self.store.admin_pool.begin().await?;
        sqlx::query(
            "INSERT INTO spaces (tenant_id, space_id, owner_principal_id, space_kind, default_branch_id, policy_config, change_seq)
             VALUES ($1, $2, $3, $4, NULL, $5, 1)",
        )
        .bind(tenant_id)
        .bind(space_id)
        .bind(&auth.principal_id)
        .bind(space_kind)
        .bind(policy_config)
        .execute(&mut *tx)
        .await?;

        sqlx::query("INSERT INTO space_routing (tenant_id, space_id, write_epoch, state, region_epoch) VALUES ($1, $2, 1, 'active', 1)")
            .bind(tenant_id)
            .bind(space_id)
            .execute(&mut *tx)
            .await?;

        sqlx::query(
            "INSERT INTO branches (tenant_id, space_id, branch_id, name, head_local_seq, head_commit_id, last_commit_at, status)
             VALUES ($1, $2, $3, 'main', 1, $4, clock_timestamp(), 'active')",
        )
        .bind(tenant_id)
        .bind(space_id)
        .bind(branch_id)
        .bind(commit_id)
        .execute(&mut *tx)
        .await?;

        sqlx::query("UPDATE spaces SET default_branch_id = $3 WHERE tenant_id = $1 AND space_id = $2")
            .bind(tenant_id)
            .bind(space_id)
            .bind(branch_id)
            .execute(&mut *tx)
            .await?;

        sqlx::query("INSERT INTO branch_lineage (tenant_id, space_id, branch_id, ancestor_branch_id, ancestor_asof_local_seq, depth) VALUES ($1, $2, $3, $3, NULL, 0)")
            .bind(tenant_id)
            .bind(space_id)
            .bind(branch_id)
            .execute(&mut *tx)
            .await?;

        for s in ScopeName::all() {
            sqlx::query("INSERT INTO space_grants (tenant_id, space_id, principal_id, scope_name) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING")
                .bind(tenant_id)
                .bind(space_id)
                .bind(&auth.principal_id)
                .bind(s.as_str())
                .execute(&mut *tx)
                .await?;
        }

        let now = chrono::Utc::now();
        let batch_hash = sha_tag(format!("init:{space_id}:{branch_id}").as_bytes());
        sqlx::query(
            "INSERT INTO space_commits (tenant_id, space_id, commit_id, branch_id, local_seq, space_seq, parent_commit_id, committed_at, author_principal_id, actor_agent_id, reason, policy_version, prev_hash, batch_hash)
             VALUES ($1, $2, $3, $4, 1, 1, NULL, $5, $6, $7, 'space init', '1', NULL, $8)",
        )
        .bind(tenant_id)
        .bind(space_id)
        .bind(commit_id)
        .bind(branch_id)
        .bind(now)
        .bind(&auth.principal_id)
        .bind(&auth.agent_id)
        .bind(&batch_hash)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO change_log (tenant_id, space_id, space_seq, branch_id, commit_id, op_kind, payload_ref)
             VALUES ($1, $2, 1, $3, $4, 'space.create', $5)",
        )
        .bind(tenant_id)
        .bind(space_id)
        .bind(branch_id)
        .bind(commit_id)
        .bind(json!({"space_kind": space_kind}))
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        let self_auth = auth.clone();
        self.store.run_in_tenant_tx(&self_auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                for (pid, vt, card, dims, auth_pol) in default_predicates() {
                    let dims_vec: Vec<String> = dims.into_iter().map(str::to_string).collect();
                    sqlx::query(
                        "INSERT INTO predicate_defs (tenant_id, space_id, predicate_id, value_type, cardinality, temporal_kind, conflict_scope_dims, authority_policy, ontology_version)
                         VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, 'state', $5, $6, '1') ON CONFLICT DO NOTHING",
                    )
                    .bind(space_id)
                    .bind(pid)
                    .bind(vt)
                    .bind(card)
                    .bind(&dims_vec)
                    .bind(auth_pol)
                    .execute(&mut *conn)
                    .await?;
                }
                Ok(())
            
    }).await;
    (tx, res)
})
})
        .await?;

        Ok(json!({
            "space_id": space_id,
            "branch_id": branch_id,
            "commit_id": commit_id,
            "space_kind": space_kind,
            "owner_principal_id": auth.principal_id,
        }))
    }

    pub async fn grant_space_scope(&self, auth: &AuthContext, space_id: Uuid, target_principal: &str, scopes: &[ScopeName]) -> SResult<()> {
        self.ensure_space_access(auth, space_id, ScopeName::Grant).await?;
        for s in scopes {
            if !auth.has_scope(*s) {
                return Err(StoreError::scope_denied(format!("cannot grant {} which caller does not hold", s.as_str())));
            }
        }
        self.grant_space_scope_admin(space_id, auth.tenant_id, target_principal, scopes).await
    }

    pub async fn grant_space_scope_admin(&self, space_id: Uuid, tenant_id: Uuid, target_principal: &str, scopes: &[ScopeName]) -> SResult<()> {
        let mut tx = self.store.admin_pool.begin().await?;
        for s in scopes {
            sqlx::query("INSERT INTO space_grants (tenant_id, space_id, principal_id, scope_name) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING")
                .bind(tenant_id)
                .bind(space_id)
                .bind(target_principal)
                .bind(s.as_str())
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("UPDATE spaces SET acl_epoch = acl_epoch + 1 WHERE tenant_id=$1 AND space_id=$2")
            .bind(tenant_id)
            .bind(space_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn ensure_space_access(&self, auth: &AuthContext, space_id: Uuid, needed: ScopeName) -> SResult<()> {
        let effective = self.resolve_space_scopes(auth, space_id).await?;
        if effective.contains(&needed) {
            Ok(())
        } else {
            Err(StoreError::space_forbidden(format!("missing {} on space {space_id}", needed.as_str())))
        }
    }

    pub async fn resolve_space_scopes(&self, auth: &AuthContext, space_id: Uuid) -> SResult<HashSet<ScopeName>> {
        if let Some(allow) = &auth.space_allowlist {
            if !allow.contains(&space_id) {
                return Ok(HashSet::new());
            }
        }
        let row = sqlx::query("SELECT owner_principal_id FROM spaces WHERE tenant_id=$1 AND space_id=$2")
            .bind(auth.tenant_id)
            .bind(space_id)
            .fetch_optional(&self.store.admin_pool)
            .await?;
        let Some(r) = row else { return Ok(HashSet::new()) };
        let owner: String = r.try_get("owner_principal_id")?;

        let mut space_grant_scopes = HashSet::new();
        if owner == auth.principal_id {
            space_grant_scopes = ScopeName::all().iter().copied().collect();
        } else {
            let rows = sqlx::query("SELECT scope_name FROM space_grants WHERE tenant_id=$1 AND space_id=$2 AND principal_id=$3")
                .bind(auth.tenant_id)
                .bind(space_id)
                .bind(&auth.principal_id)
                .fetch_all(&self.store.admin_pool)
                .await?;
            for row in rows {
                let s: String = row.try_get("scope_name")?;
                if let Ok(sn) = s.parse::<ScopeName>() {
                    space_grant_scopes.insert(sn);
                }
            }
        }

        let mut effective = HashSet::new();
        for s in &space_grant_scopes {
            if auth.has_scope(*s) {
                effective.insert(*s);
            }
        }
        Ok(effective)
    }

    pub async fn get_allowed_space_ids(&self, auth: &AuthContext) -> SResult<Vec<Uuid>> {
        let rows = sqlx::query(
            "SELECT DISTINCT s.space_id FROM spaces s
             LEFT JOIN space_grants g ON g.tenant_id=s.tenant_id AND g.space_id=s.space_id AND g.principal_id=$2 AND g.scope_name='memory:read'
             WHERE s.tenant_id=$1 AND (s.owner_principal_id=$2 OR g.scope_name='memory:read')
             ORDER BY s.space_id",
        )
        .bind(auth.tenant_id)
        .bind(&auth.principal_id)
        .fetch_all(&self.store.admin_pool)
        .await?;
        let mut ids: Vec<Uuid> = rows.iter().map(|r| r.get::<Uuid, _>("space_id")).collect();
        if let Some(allow) = &auth.space_allowlist {
            ids.retain(|id| allow.contains(id));
        }
        Ok(ids)
    }

    pub async fn ensure_entity(conn: &mut PgConnection, space_id: Uuid, entity_id: Uuid, entity_type: &str, canonical_name: &str) -> SResult<Uuid> {
        sqlx::query(
            "INSERT INTO entities (tenant_id, space_id, entity_id, entity_type, canonical_name)
             VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4) ON CONFLICT (tenant_id, space_id, entity_id) DO NOTHING",
        )
        .bind(space_id)
        .bind(entity_id)
        .bind(normalize_entity_type_str(entity_type))
        .bind(if canonical_name.trim().is_empty() { entity_id.to_string() } else { canonical_name.chars().take(512).collect::<String>() })
        .execute(&mut *conn)
        .await?;
        Ok(entity_id)
    }

    pub async fn resolve_or_create_entity_by_name(&self, conn: &mut PgConnection, space_id: Uuid, name: &str, entity_type: &str) -> SResult<Uuid> {
        let clean_name = name.trim().trim_matches(|c: char| c == '，' || c == '。' || c == ',' || c == '.' || c == '"' || c == '\'').to_string();
        let cache_key = format!("{space_id}:{clean_name}");
        if let Some(cached) = self.entity_cache.get(&cache_key) {
            if let Some(id_str) = cached.get("entity_id").and_then(Value::as_str) {
                if let Ok(id) = Uuid::parse_str(id_str) {
                    return Ok(id);
                }
            }
        }
        let existing: Option<Uuid> = sqlx::query_scalar(
            "SELECT entity_id FROM entities WHERE space_id=$1 AND lower(canonical_name)=lower($2) ORDER BY created_at ASC LIMIT 1",
        )
        .bind(space_id)
        .bind(&clean_name)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(id) = existing {
            self.entity_cache.insert(cache_key, json!({"entity_id": id.to_string()}));
            return Ok(id);
        }
        let id = Uuid::now_v7();
        Self::ensure_entity(conn, space_id, id, entity_type, &clean_name).await?;
        let norm_alias = clean_name.to_lowercase();
        sqlx::query(
            "INSERT INTO entity_aliases (tenant_id, space_id, entity_id, normalized_alias, language) VALUES (memtrace_ticket_tenant(), $1, $2, $3, NULL) ON CONFLICT DO NOTHING",
        )
        .bind(space_id)
        .bind(id)
        .bind(&norm_alias)
        .execute(&mut *conn)
        .await?;
        self.entity_cache.insert(cache_key, json!({"entity_id": id.to_string()}));
        Ok(id)
    }

    pub async fn get_or_insert_predicate(conn: &mut PgConnection, space_id: Uuid, predicate_id: &str, value_type: &str, cardinality: &str) -> SResult<Value> {
        sqlx::query(
            "INSERT INTO predicate_defs (tenant_id, space_id, predicate_id, value_type, cardinality, temporal_kind, conflict_scope_dims, authority_policy, ontology_version)
             VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, 'state', '{}', 'latest_verified_same_tier', '1')
             ON CONFLICT (tenant_id, space_id, predicate_id) DO NOTHING",
        )
        .bind(space_id)
        .bind(predicate_id)
        .bind(value_type)
        .bind(cardinality)
        .execute(&mut *conn)
        .await?;
        let row = sqlx::query("SELECT to_jsonb(p.*) AS j FROM predicate_defs p WHERE space_id=$1 AND predicate_id=$2")
            .bind(space_id)
            .bind(predicate_id)
            .fetch_one(&mut *conn)
            .await?;
        Ok(row.try_get("j")?)
    }

    pub async fn ensure_slot_id(conn: &mut PgConnection, space_id: Uuid, subject_entity_id: Uuid, predicate_id: &str, scope: &Value) -> SResult<Uuid> {
        let sh = scope_hash(scope).map_err(StoreError::from)?;
        let mut tx_locked = sqlx::query("SELECT slot_id FROM slots WHERE space_id=$1 AND subject_entity_id=$2 AND predicate_id=$3 AND scope_hash=$4 FOR UPDATE");
        tx_locked = tx_locked.bind(space_id).bind(subject_entity_id).bind(predicate_id).bind(&sh);
        if let Some(row) = tx_locked.fetch_optional(&mut *conn).await? {
            return Ok(row.try_get::<Uuid, _>("slot_id")?);
        }
        let slot_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO slots (tenant_id, space_id, slot_id, subject_entity_id, predicate_id, scope_hash)
             VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
        )
        .bind(space_id)
        .bind(slot_id)
        .bind(subject_entity_id)
        .bind(predicate_id)
        .bind(&sh)
        .execute(&mut *conn)
        .await?;
        let row = sqlx::query("SELECT slot_id FROM slots WHERE space_id=$1 AND subject_entity_id=$2 AND predicate_id=$3 AND scope_hash=$4")
            .bind(space_id)
            .bind(subject_entity_id)
            .bind(predicate_id)
            .bind(&sh)
            .fetch_one(&mut *conn)
            .await?;
        Ok(row.try_get::<Uuid, _>("slot_id")?)
    }
}



pub fn normalize_entity_type_str(raw: &str) -> String {
    let cleaned: String = raw.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if cleaned.is_empty() {
        return "Entity".into();
    }
    let mut it = cleaned.chars();
    let f = it.next().unwrap_or('E').to_ascii_uppercase();
    let r: String = it.collect();
    format!("{f}{r}").chars().take(64).collect()
}
