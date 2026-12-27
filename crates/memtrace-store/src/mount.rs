use chrono::{Duration, Utc};
use serde_json::{json, Value};
use sqlx::Row;
use uuid::Uuid;

use memtrace_core::types::{ScopeName, MountMode};

use crate::authz::{generate_opaque_handle, AuthContext};
use crate::commits::fork_branch_internal;
use crate::engine::Engine;
use crate::error::{StoreError, SResult};

fn mount_item_json(row: &sqlx::postgres::PgRow) -> SResult<Value> {
    let mount_id: String = row.try_get("mount_id")?;
    let mode: String = row.try_get("mode")?;
    let space_id: Uuid = row.try_get("space_id")?;
    let branch_id: Option<Uuid> = row.try_get("branch_id")?;
    let expires_at: chrono::DateTime<Utc> = row.try_get("expires_at")?;
    let mut o = json!({
        "mount_id": mount_id,
        "mode": mode,
        "space_id": space_id,
        "expires_at": expires_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    });
    if let Some(b) = branch_id {
        o["branch_id"] = json!(b);
    }
    Ok(o)
}

impl Engine {
    pub async fn tool_mount(&self, auth: &AuthContext, input: &Value) -> SResult<Value> {
        let action = input.get("action").and_then(Value::as_str).unwrap_or("").to_string();
        match action.as_str() {
            "list" => {
                let rows = self.store.run_in_tenant_tx(auth, |mut tx| {

                    
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                        sqlx::query("SELECT mount_id, mode, space_id, branch_id, expires_at FROM mounts WHERE revoked_at IS NULL ORDER BY created_at DESC LIMIT 200")
                            .fetch_all(&mut *conn).await.map_err(StoreError::from)
                    
    }).await;
    (tx, res)
})
}).await?;
                let mut mounts = Vec::new();
                for r in &rows {
                    mounts.push(mount_item_json(r)?);
                }
                Ok(json!({"mounts": mounts}))
            }
            "describe" => {
                let mid = input.get("mount_id").and_then(Value::as_str).ok_or_else(|| StoreError::invalid_params("mount_id required for describe"))?;
                let rows = self.store.run_in_tenant_tx(auth, |mut tx| {

                    
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                        sqlx::query("SELECT mount_id, mode, space_id, branch_id, expires_at FROM mounts WHERE mount_id=$1")
                            .bind(mid).fetch_all(&mut *conn).await.map_err(StoreError::from)
                    
    }).await;
    (tx, res)
})
}).await?;
                let mut mounts = Vec::new();
                for r in &rows {
                    mounts.push(mount_item_json(r)?);
                }
                if mounts.is_empty() {
                    return Err(StoreError::business("MTX-MOUNT-REVOKED", "mount not found for current principal"));
                }
                Ok(json!({"mounts": mounts}))
            }
            "revoke" => {
                if let Some(mid) = input.get("mount_id").and_then(Value::as_str) {
                    let mid_s = mid.to_string();
                    let n = self.store.run_in_tenant_tx(auth, |mut tx| {

                        
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                            let r = sqlx::query("UPDATE mounts SET revoked_at=clock_timestamp() WHERE mount_id=$1 AND revoked_at IS NULL")
                                .bind(&mid_s).execute(&mut *conn).await?;
                            Ok(r.rows_affected())
                        
    }).await;
    (tx, res)
})
}).await?;
                    if n == 0 {
                        return Err(StoreError::business("MTX-MOUNT-REVOKED", "mount not found or already revoked for this principal"));
                    }
                    return Ok(json!({"mounts": []}));
                }
                if let Some(mp) = input.get("mount_profile_id").and_then(Value::as_str) {
                    let mp_s = mp.to_string();
                    self.store.run_in_tenant_tx(auth, |mut tx| {

                        
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                            sqlx::query("UPDATE mount_profiles SET revoked_at=clock_timestamp() WHERE mount_profile_id=$1 AND owner_principal_id=$2")
                                .bind(&mp_s).bind(&auth.principal_id).execute(&mut *conn).await?;
                            Ok(())
                        
    }).await;
    (tx, res)
})
}).await?;
                    return Ok(json!({"mounts": [], "mount_profile_id": mp}));
                }
                Err(StoreError::invalid_params("mount_id or mount_profile_id required for revoke"))
            }
            "create" => self.create_mount_or_profile(auth, input).await,
            _ => Err(StoreError::invalid_params(format!("unsupported mount action '{action}'"))),
        }
    }

    async fn create_mount_or_profile(&self, auth: &AuthContext, input: &Value) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        let identity_policy = input.get("identity_policy").and_then(Value::as_str).unwrap_or("provenance_preserve");
        if identity_policy == "persona_transfer" && !auth.persona_transfer_authorized {
            return Err(StoreError::business("POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED", "persona_transfer requires explicit authorization"));
        }

        let ttl = input.get("ttl_seconds").and_then(Value::as_i64).unwrap_or(86_400).clamp(60, 31_536_000);
        let expires_at = Utc::now() + Duration::seconds(ttl);
        let name = input.get("name").and_then(Value::as_str).unwrap_or("memtrace-mounted").to_string();
        let budget_tokens = input.get("budget_tokens").and_then(Value::as_i64).unwrap_or(2000).max(128);

        let space_refs: Vec<Value> = match input.get("space_refs").and_then(Value::as_array).filter(|a| !a.is_empty()) {
            Some(arr) => arr.clone(),
            None => {
                if let Some(mp_id) = input.get("mount_profile_id").and_then(Value::as_str) {
                    let prof = self.load_mount_profile_row(auth, mp_id).await?.ok_or_else(|| StoreError::not_found("mount profile not found"))?;
                    prof["spec"]["spaces"].as_array().cloned().unwrap_or_default()
                } else {
                    return Err(StoreError::invalid_params("space_refs required for mount create"));
                }
            }
        };

        // If explicit mount_profile_id requested for creation of a named profile only, create profile with spec.
        let explicit_profile = input.get("mount_profile_id").and_then(Value::as_str).filter(|s| s.starts_with("mprof_"));

        let mut out_mounts = Vec::new();
        let mut spec_spaces = Vec::new();
        let mut allowed_scopes = vec![ScopeName::Read.as_str().to_string()];
        let mut any_write = false;

        for sref in &space_refs {
            let sid = Uuid::parse_str(sref.get("space_id").and_then(Value::as_str).unwrap_or(""))
                .map_err(|_| StoreError::invalid_params("space_refs item requires valid space_id"))?;
            let mode_s = sref.get("mode").and_then(Value::as_str).unwrap_or("live_ro");
            let mode = mode_s.parse::<MountMode>().map_err(|e| StoreError::invalid_params(e.to_string()))?;
            self.ensure_space_access(auth, sid, ScopeName::Read).await?;

            let ref_name = sref.get("ref_name").and_then(Value::as_str);
            let commit_s = sref.get("commit_id").and_then(Value::as_str);
            let base_bid = self.resolve_branch_for_space(auth, sid, ref_name, commit_s).await?;

            let mut effective_branch = base_bid;
            let mut pinned_commit: Option<Uuid> = commit_s.and_then(|s| Uuid::parse_str(s).ok());

            match mode {
                MountMode::LiveRo => {
                    self.ensure_space_access(auth, sid, ScopeName::Read).await?;
                }
                MountMode::LiveRw => {
                    self.ensure_space_access(auth, sid, ScopeName::Write).await?;
                    any_write = true;
                }
                MountMode::Snapshot => {
                    pinned_commit = Some(match pinned_commit {
                        Some(c) => c,
                        None => {
                            let bm = self.resolve_branch_meta_for_read(auth, sid, base_bid).await?;
                            bm.head_commit_id
                        }
                    });
                }
                MountMode::Fork | MountMode::Overlay => {
                    let src_meta = self.resolve_branch_meta_for_read(auth, sid, base_bid).await?;
                    let short_sfx = Uuid::now_v7().simple().to_string()[..6].to_string();
                    let agent_tag: String = auth.agent_id.replace(':', "-").chars().take(20).collect();
                    let nm = if mode == MountMode::Overlay {
                        format!("overlay-{agent_tag}-{short_sfx}")
                    } else {
                        format!("fork-{agent_tag}-{short_sfx}")
                    };
                    let author = auth.principal_id.clone();
                    let agent = auth.agent_id.clone();
                    let nm_clone = nm.clone();
                    let (new_b, _) = self.store.run_space_tx(sid, auth, |mut tx| {

                        let nm_in = nm_clone.clone();
                        
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                            fork_branch_internal(&mut *conn, sid, base_bid, Some(src_meta.head_local_seq), &nm_in, &author, &agent).await
                        
    }).await;
    (tx, res)
})
}).await?;
                    effective_branch = new_b;
                    // Set branch owner to mounting principal for private COW branch governance (admin pool column update).
                    let admin_pool = self.store.resolve_space_admin_pool(sid).await?;
                    sqlx::query("UPDATE branches SET owner_principal_id=$3 WHERE tenant_id=$1 AND space_id=$2 AND branch_id=$4")
                        .bind(auth.tenant_id).bind(sid).bind(&auth.principal_id).bind(new_b)
                        .execute(&admin_pool).await?;
                    let _ = pinned_commit;
                    pinned_commit = None;
                    if mode == MountMode::Overlay && !self.ensure_space_access(auth, sid, ScopeName::Write).await.is_ok() {
                        // Overlay private branch writes are permitted to branch owner with read on space.
                    }
                }
            }

            if matches!(mode, MountMode::LiveRw) {
                any_write = true;
            }

            let mut sp_entry = json!({
                "space_id": sid,
                "mode": mode_s,
                "branch_id": effective_branch,
                "priority": sref.get("priority").and_then(Value::as_i64).unwrap_or(0),
            });
            if let Some(pc) = pinned_commit {
                sp_entry["commit_id"] = json!(pc.to_string());
            }
            spec_spaces.push(sp_entry);

            // Create concrete mount handle bound to current principal.
            let mount_id = generate_opaque_handle("mh_");
            let branch_for_row = match mode {
                MountMode::LiveRo | MountMode::LiveRw => None,
                _ => Some(effective_branch),
            };
            let branch_for_row_live = Some(effective_branch);
            let row_branch = branch_for_row.or(branch_for_row_live);
            let mode_s2 = mode_s.to_string();
            let mid2 = mount_id.clone();
            let pid_bind = pinned_commit;
            let exp = expires_at;
            self.store.run_in_tenant_tx(auth, |mut tx| {

                
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

    let mid_in = mid2.clone();
                let ms_in = mode_s2.clone();
                sqlx::query(
                        "INSERT INTO mounts (tenant_id, mount_id, owner_principal_id, space_id, branch_id, mode, pinned_commit_id, expires_at)
                         VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7)",
                    )
                    .bind(&mid_in).bind(&auth.principal_id).bind(sid).bind(row_branch).bind(&ms_in).bind(pid_bind).bind(exp)
                    .execute(&mut *conn).await?;
                    Ok(())
                
    }).await;
    (tx, res)
})
}).await?;

            let mut item = json!({"mount_id": mount_id, "mode": mode_s, "space_id": sid});
            if let Some(rb) = row_branch {
                item["branch_id"] = json!(rb);
            }
            item["expires_at"] = json!(expires_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
            out_mounts.push(item);
        }

        if any_write {
            allowed_scopes.push(ScopeName::Write.as_str().to_string());
        }

        let mprof_id = explicit_profile.map(str::to_string).unwrap_or_else(|| generate_opaque_handle("mprof_"));
        let name_for_prof = name.clone();
        let spec = json!({
            "spaces": spec_spaces,
            "budget_tokens": budget_tokens,
            "identity_policy": identity_policy,
            "name": name,
        });
        let spec_clone = spec.clone();
        let mprof_c = mprof_id.clone();
        let allowed_clone = allowed_scopes.clone();
self.store.run_in_tenant_tx(auth, |mut tx| {

            let mp_c2 = mprof_c.clone();
            let nm_c2 = name_for_prof.clone();
            let sp_c2 = spec_clone.clone();
            let al_c2 = allowed_clone.clone();
            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                sqlx::query(
                    "INSERT INTO mount_profiles (tenant_id, mount_profile_id, owner_principal_id, name, spec, allowed_scopes)
                     VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5)
                     ON CONFLICT (tenant_id, mount_profile_id) DO UPDATE SET spec=EXCLUDED.spec, allowed_scopes=EXCLUDED.allowed_scopes",
                )
                .bind(&mp_c2).bind(&auth.principal_id).bind(&nm_c2).bind(&sp_c2).bind(&al_c2)
                .execute(&mut *conn).await?;
                Ok(())
            
    }).await;
    (tx, res)
})
}).await?;

        let endpoint_url = format!("{}/mcp/mounts/{}", self.config.public_base_url.trim_end_matches('/'), mprof_id);
        let slug: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c.to_ascii_lowercase() } else { '-' }).collect();
        let slug_clean = slug.trim_matches('-').chars().take(32).collect::<String>();
        let key_name = if slug_clean.is_empty() { "memtrace-mounted".into() } else { format!("memtrace-{slug_clean}") };
        let mcp_config = json!({
            "mcpServers": {
                key_name: { "type": "http", "url": endpoint_url }
            }
        });

        Ok(json!({
            "mounts": out_mounts,
            "mount_profile_id": mprof_id,
            "endpoint_url": endpoint_url,
            "mcp_config": mcp_config,
        }))
    }
}
