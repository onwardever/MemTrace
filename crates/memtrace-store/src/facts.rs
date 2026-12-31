use chrono::{DateTime, Utc};
use chacha20poly1305::{aead::{Aead, KeyInit}, XChaCha20Poly1305, XNonce};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use memtrace_core::conflict::{resolve_conflict, ConflictAction};
use memtrace_core::hash::{scope_hash, sha_tag};
use memtrace_core::policy::sanitize_text;
use memtrace_core::types::{default_source_trust_tier, ScopeName, SourceKind};

use crate::authz::AuthContext;
use crate::commits::{append_audit, commit_batch, load_branch_meta, resolve_branch_ref, BranchEventSpec, BranchMeta, CommitOutcome};
use crate::embed::vec_to_literal;
use crate::engine::Engine;
use crate::error::{StoreError, SResult};
use crate::fact_view::{query_visible_facts, FactView};
use crate::search_text::{redact_secrets, to_index_terms};

pub struct FactWriteSpec {
    pub subject_entity_id: Uuid,
    pub predicate_id: String,
    pub object_entity_id: Option<Uuid>,
    pub object_value: Option<Value>,
    pub scope: Value,
    pub valid_from: DateTime<Utc>,
    pub valid_to: Option<DateTime<Utc>>,
    pub time_precision: String,
    pub modality: String,
    pub polarity: String,
    pub confidence: f64,
    pub trust_tier: String,
    pub source_kind: String,
    pub epistemic_origin: String,
    pub reference_time: DateTime<Utc>,
    pub assertion_id: Option<Uuid>,
    pub assertion_statement: String,
    pub expected_revision_id: Option<Uuid>,
    pub explicit_user_correction: bool,
    pub explicit_time_anchor: bool,
}

pub struct FactWriteOutcome {
    pub revision_id: Uuid,
    pub assertion_id: Uuid,
    pub commit: CommitOutcome,
    pub deduplicated: bool,
    pub reason_code: String,
}

pub struct EpisodeInput {
    pub content_text: String,
    pub session_id: Option<String>,
    pub experiencer_id: String,
    pub subject_ids: Vec<String>,
    pub source_kind: String,
    pub trust_tier: String,
    pub modality: String,
    pub polarity: String,
    pub reference_time: DateTime<Utc>,
    pub occurred_from: DateTime<Utc>,
    pub occurred_to: Option<DateTime<Utc>>,
    pub time_precision: String,
    pub time_zone: Option<String>,
    pub time_text: Option<String>,
    pub import_batch_id: Option<Uuid>,
    pub sensitivity: String,
    pub retention_until: Option<DateTime<Utc>>,
}


pub async fn record_branch_episode(conn: &mut sqlx::PgConnection, space_id: Uuid, branch_id: Uuid, episode_id: Uuid, local_seq: i64) -> SResult<()> {
    sqlx::query("INSERT INTO branch_episodes (tenant_id, space_id, branch_id, episode_id, local_seq) VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4) ON CONFLICT DO NOTHING")
        .bind(space_id).bind(branch_id).bind(episode_id).bind(local_seq)
        .execute(&mut *conn).await?;
    Ok(())
}

pub async fn insert_episode_row(conn: &mut PgConnection, space_id: Uuid, input: &EpisodeInput) -> SResult<(Uuid, String, i64, i64)> {
    let episode_id = Uuid::now_v7();
    let body = sanitize_text(&input.content_text);
    let (body, _) = redact_secrets(&body);
    let content_hash = sha_tag(body.as_bytes());
    let content_json = json!({"inline_text": body});
    let index_body = to_index_terms(&body);

    sqlx::query(
        "INSERT INTO episodes (tenant_id, space_id, episode_id, session_id, actor_id, experiencer_id, subject_ids, source_kind, trust_tier, modality, polarity, reference_time, occurred_from, occurred_to, time_precision, time_zone, time_text, content, content_sha256, search_body, import_batch_id, sensitivity, retention_until)
         VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22)",
    )
    .bind(space_id)
    .bind(episode_id)
    .bind(&input.session_id)
    .bind(&input.experiencer_id)
    .bind(&input.experiencer_id)
    .bind(&input.subject_ids)
    .bind(&input.source_kind)
    .bind(&input.trust_tier)
    .bind(&input.modality)
    .bind(&input.polarity)
    .bind(input.reference_time)
    .bind(input.occurred_from)
    .bind(input.occurred_to)
    .bind(&input.time_precision)
    .bind(&input.time_zone)
    .bind(&input.time_text)
    .bind(&content_json)
    .bind(&content_hash)
    .bind(&body)
    .bind(input.import_batch_id)
    .bind(&input.sensitivity)
    .bind(input.retention_until)
    .execute(&mut *conn)
    .await?;

    sqlx::query(
        "INSERT INTO search_documents (tenant_id, space_id, item_kind, item_id, body)
         VALUES (memtrace_ticket_tenant(), $1, 'episode', $2, $3)
         ON CONFLICT (tenant_id, space_id, item_kind, item_id) DO UPDATE SET body = EXCLUDED.body, updated_at = clock_timestamp()",
    )
    .bind(space_id)
    .bind(episode_id)
    .bind(&index_body)
    .execute(&mut *conn)
    .await?;

    Ok((episode_id, content_hash, 0, body.len() as i64))
}

#[allow(clippy::too_many_arguments)]
pub async fn upsert_embedding_row(
    conn: &mut PgConnection,
    space_id: Uuid,
    profile_id: &str,
    rep_kind: &str,
    item_id: Uuid,
    text: &str,
    vec: &[f32],
    source_kind_str: &str,
) -> SResult<()> {
    let key_hash = sha_tag(format!("{item_id}:{}", sha_tag(text.as_bytes())).as_bytes());
    let lit = vec_to_literal(vec);
    sqlx::query(
        "INSERT INTO embeddings_mp_default (tenant_id, space_id, model_profile_id, rep_kind, content_sha256, embedding, source_item_id, source_item_kind)
         VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, CAST($5 AS vector), $6, $7)
         ON CONFLICT (tenant_id, space_id, model_profile_id, rep_kind, content_sha256)
         DO UPDATE SET embedding = EXCLUDED.embedding, source_item_id = EXCLUDED.source_item_id, source_item_kind = EXCLUDED.source_item_kind",
    )
    .bind(space_id)
    .bind(profile_id)
    .bind(rep_kind)
    .bind(&key_hash)
    .bind(&lit)
    .bind(item_id)
    .bind(source_kind_str)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

#[allow(clippy::type_complexity)]
async fn insert_evidence_link(
    conn: &mut PgConnection,
    space_id: Uuid,
    rev_id: Uuid,
    evidence: Option<(Uuid, Option<i64>, Option<i64>, Option<String>)>,
) -> SResult<()> {
    if let Some((ep_id, s, e, qh)) = evidence {
        let (s_v, e_v, q_v) = match (s, e, qh) {
            (Some(s), Some(e), Some(q)) if e > s && s >= 0 => (Some(s), Some(e), Some(q)),
            _ => (None, None, None),
        };
        sqlx::query(
            "INSERT INTO evidence_links (tenant_id, space_id, evidence_id, revision_id, episode_id, role, span_start, span_end, quote_sha256)
             VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, 'supports', $5, $6, $7)",
        )
        .bind(space_id)
        .bind(Uuid::now_v7())
        .bind(rev_id)
        .bind(ep_id)
        .bind(s_v)
        .bind(e_v)
        .bind(q_v)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub async fn write_fact_in_tx(
    engine: &Engine,
    conn: &mut PgConnection,
    space_id: Uuid,
    branch_meta: &BranchMeta,
    auth: &AuthContext,
    spec: &FactWriteSpec,
    evidence: Option<(Uuid, Option<i64>, Option<i64>, Option<String>)>,
    precomputed_vec: Option<&[f32]>,
    conflict_policy: Option<&str>,
) -> SResult<FactWriteOutcome> {
    let value_type = if spec.object_entity_id.is_some() {
        "entity"
    } else {
        match spec.object_value.as_ref() {
            Some(Value::String(_)) => "string",
            Some(Value::Bool(_)) => "boolean",
            Some(Value::Number(_)) => "number",
            _ => "json",
        }
    };
    let subj_exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM entities WHERE space_id=$1 AND entity_id=$2)")
        .bind(space_id).bind(spec.subject_entity_id).fetch_one(&mut *conn).await?;
    if !subj_exists {
        return Err(StoreError::not_found(format!("fact.subject_entity_id {} not found in space", spec.subject_entity_id)));
    }
    if let Some(oe) = spec.object_entity_id {
        let obj_exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM entities WHERE space_id=$1 AND entity_id=$2)")
            .bind(space_id).bind(oe).fetch_one(&mut *conn).await?;
        if !obj_exists {
            return Err(StoreError::not_found(format!("fact.object_entity_id {} not found in space", oe)));
        }
    }
    let pred = Engine::get_or_insert_predicate(conn, space_id, &spec.predicate_id, value_type, "many").await?;
    let cardinality = pred.get("cardinality").and_then(Value::as_str).unwrap_or("many").to_string();
    let actual_vtype = pred.get("value_type").and_then(Value::as_str).unwrap_or(value_type).to_string();

    let mut object_entity_id = spec.object_entity_id;
    let object_value = if actual_vtype == "entity" {
        if object_entity_id.is_none() {
            if let Some(Value::String(s)) = &spec.object_value {
                object_entity_id = Some(engine.resolve_or_create_entity_by_name(conn, space_id, s, "entity").await?);
            }
        }
        None
    } else {
        if object_entity_id.is_none() && spec.object_value.is_none() {
            return Err(StoreError::invalid_params("fact requires object_value or object_entity_id"));
        }
        spec.object_value.clone()
    };
    if actual_vtype == "entity" && object_entity_id.is_none() {
        return Err(StoreError::invalid_params(format!("predicate {} expects entity object", spec.predicate_id)));
    }

    let slot_id = if cardinality == "one_per_scope" {
        Some(Engine::ensure_slot_id(conn, space_id, spec.subject_entity_id, &spec.predicate_id, &spec.scope).await?)
    } else {
        None
    };
    if let Some(sid) = slot_id {
        sqlx::query("SELECT slot_id FROM slots WHERE space_id=$1 AND slot_id=$2 FOR UPDATE")
            .bind(space_id)
            .bind(sid)
            .execute(&mut *conn)
            .await?;
    }

    let mut existing = query_visible_facts(&mut *conn, space_id, branch_meta.branch_id, branch_meta.head_local_seq, spec.valid_from, false, &[], &[]).await?;
    existing.retain(|f| match slot_id {
        Some(sid) => f.slot_id == Some(sid),
        None => f.predicate_id == spec.predicate_id && f.subject_entity_id == spec.subject_entity_id,
    });

    if let Some(expected_rev) = spec.expected_revision_id {
        if !existing.iter().any(|f| f.revision_id == expected_rev) {
            return Err(StoreError::version_conflict(format!("expected revision {expected_rev} is not current for slot")));
        }
    }

    let subject_name: String = sqlx::query_scalar("SELECT canonical_name FROM entities WHERE space_id=$1 AND entity_id=$2")
        .bind(space_id)
        .bind(spec.subject_entity_id)
        .fetch_optional(&mut *conn)
        .await?
        .flatten()
        .unwrap_or_else(|| spec.subject_entity_id.to_string());
    let object_label = if let Some(oid) = object_entity_id {
        sqlx::query_scalar::<_, String>("SELECT canonical_name FROM entities WHERE space_id=$1 AND entity_id=$2")
            .bind(space_id)
            .bind(oid)
            .fetch_optional(&mut *conn)
            .await?.unwrap_or_else(|| oid.to_string())
    } else {
        object_value.as_ref().and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| object_value.as_ref().map(Value::to_string).unwrap_or_default())
    };
    let statement = if spec.assertion_statement.is_empty() { format!("{subject_name} {} {}", spec.predicate_id, object_label) } else { spec.assertion_statement.clone() };

    let incoming_aid = spec.assertion_id.unwrap_or_else(Uuid::now_v7);
    let obj_json = if let Some(oid) = object_entity_id { json!({"kind":"entity","entity_id":oid.to_string()}) } else { json!({"kind":"value","value":object_value}) };
    let mut incoming_json = json!({
        "assertion_id": incoming_aid.to_string(),
        "object": obj_json,
        "scope": spec.scope,
        "valid_during": {
            "from": spec.valid_from.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
            "to": spec.valid_to.map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)),
        },
        "trust_tier": spec.trust_tier,
        "source_kind": spec.source_kind,
        "epistemic_origin": spec.epistemic_origin,
        "modality": spec.modality,
        "reference_time": spec.reference_time.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        "explicit_time_anchor": spec.explicit_time_anchor,
    });
    if spec.explicit_user_correction {
        incoming_json["explicit_user_correction"] = json!(true);
    }
    let existing_json: Vec<Value> = existing.iter().map(FactView::to_conflict_json).collect();

    let mut resolution = resolve_conflict(&incoming_json, &existing_json, &pred);
    if let Some(cp) = conflict_policy {
        if cp == "keep_scoped_both" {
            resolution.action = ConflictAction::CoexistScope;
            resolution.reason_code = "KEEP_SCOPED_BOTH".into();
            resolution.incoming_status = "active".into();
            resolution.supersede_assertion_ids.clear();
            resolution.state_overrides.clear();
        } else if cp == "fail_on_conflict" && !matches!(resolution.action, ConflictAction::InsertNew | ConflictAction::CoexistMulti) {
            return Err(StoreError::business("MTX-IMPORT-CONFLICT", "fail_on_conflict policy rejected overlap"));
        }
    }

    {
        let mut ex_rev_ids: Vec<String> = existing.iter().map(|f| f.revision_id.to_string()).collect();
        ex_rev_ids.sort();
        let auto_state = json!({
            "kind": "auto_policy_input",
            "predicate_id": spec.predicate_id.clone(),
            "subject_entity_id": spec.subject_entity_id.to_string(),
            "incoming": incoming_json,
            "existing_revision_ids": ex_rev_ids,
            "conflict_policy": conflict_policy,
            "policy_version": memtrace_core::adjudication::CONFLICT_POLICY_VERSION,
        });
        let auto_ish = memtrace_core::adjudication::canonical_hash(&auto_state);
        let auto_verdict = json!({
            "action": format!("{:?}", resolution.action),
            "reason_code": resolution.reason_code.clone(),
            "incoming_status": resolution.incoming_status.clone(),
            "supersede_assertion_ids": resolution.supersede_assertion_ids.clone(),
        });
        crate::adjudication::record_auto_policy_tx(&mut *conn, space_id, &incoming_aid.to_string(), &auto_ish, &auto_verdict, &auth.principal_id).await?;
    }

    if resolution.action == ConflictAction::MergeEvidenceDuplicate && !existing.is_empty() {
        let ex = &existing[0];
        insert_evidence_link(&mut *conn, space_id, ex.revision_id, evidence).await?;
        let cur = CommitOutcome {
            commit_id: branch_meta.head_commit_id,
            branch_id: branch_meta.branch_id,
            local_seq: branch_meta.head_local_seq,
            space_seq: 0,
            committed_at: Utc::now(),
        };
        return Ok(FactWriteOutcome { revision_id: ex.revision_id, assertion_id: ex.assertion_id, commit: cur, deduplicated: true, reason_code: resolution.reason_code });
    }

    let mut events: Vec<BranchEventSpec> = Vec::new();
    let mut link_pairs: Vec<(Uuid, Uuid)> = Vec::new();

    for aid in &resolution.supersede_assertion_ids {
        if let Some(ex) = existing.iter().find(|f| f.assertion_id.to_string() == *aid) {
            if ex.valid_from < spec.valid_from {
                let narrowed_to = match ex.valid_to {
                    Some(end) if end <= spec.valid_from => ex.valid_to,
                    _ => Some(spec.valid_from),
                };
                if narrowed_to.map(|t| t > ex.valid_from).unwrap_or(false) {
                    let narrowed_rev_id = Uuid::now_v7();
                    sqlx::query(
                        "INSERT INTO assertion_revisions (tenant_id, space_id, revision_id, assertion_id, slot_id, subject_entity_id, predicate_id, object_entity_id, object_value, scope, scope_hash, valid_from, valid_to, time_precision, reference_time, modality, polarity, confidence, initial_status, epistemic_origin, trust_tier, source_kind, assertion_statement)
                         SELECT tenant_id, space_id, $2, assertion_id, slot_id, subject_entity_id, predicate_id, object_entity_id, object_value, scope, scope_hash, valid_from, $3, time_precision, reference_time, modality, polarity, confidence, 'active', epistemic_origin, trust_tier, source_kind, assertion_statement
                         FROM assertion_revisions WHERE space_id=$1 AND revision_id=$4",
                    )
                    .bind(space_id)
                    .bind(narrowed_rev_id)
                    .bind(narrowed_to)
                    .bind(ex.revision_id)
                    .execute(&mut *conn)
                    .await?;
                    events.push(BranchEventSpec { assertion_id: ex.assertion_id, revision_id: Some(narrowed_rev_id), state: "active".into() });
                    link_pairs.push((narrowed_rev_id, ex.revision_id));
                    continue;
                }
            }
            events.push(BranchEventSpec { assertion_id: ex.assertion_id, revision_id: Some(ex.revision_id), state: "superseded".into() });
            link_pairs.push((ex.revision_id, ex.revision_id));
        }
    }

    for (aid_str, new_state) in &resolution.state_overrides {
        if let Ok(aid_uuid) = Uuid::parse_str(aid_str) {
            if let Some(ex) = existing.iter().find(|f| f.assertion_id == aid_uuid) {
                events.push(BranchEventSpec { assertion_id: ex.assertion_id, revision_id: Some(ex.revision_id), state: new_state.clone() });
            }
        }
    }

    let rev_id = Uuid::now_v7();
    let sh = scope_hash(&spec.scope).map_err(StoreError::from)?;
    sqlx::query(
        "INSERT INTO assertion_revisions (tenant_id, space_id, revision_id, assertion_id, slot_id, subject_entity_id, predicate_id, object_entity_id, object_value, scope, scope_hash, valid_from, valid_to, time_precision, reference_time, modality, polarity, confidence, initial_status, epistemic_origin, trust_tier, source_kind, assertion_statement)
         VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22)",
    )
    .bind(space_id)
    .bind(rev_id)
    .bind(incoming_aid)
    .bind(slot_id)
    .bind(spec.subject_entity_id)
    .bind(&spec.predicate_id)
    .bind(object_entity_id)
    .bind(&object_value)
    .bind(&spec.scope)
    .bind(&sh)
    .bind(spec.valid_from)
    .bind(spec.valid_to)
    .bind(&spec.time_precision)
    .bind(spec.reference_time)
    .bind(&spec.modality)
    .bind(&spec.polarity)
    .bind(spec.confidence)
    .bind(&resolution.incoming_status)
    .bind(&spec.epistemic_origin)
    .bind(&spec.trust_tier)
    .bind(&spec.source_kind)
    .bind(&statement)
    .execute(&mut *conn)
    .await?;

    events.push(BranchEventSpec { assertion_id: incoming_aid, revision_id: Some(rev_id), state: resolution.incoming_status.clone() });
    let ev_ep_id: Option<Uuid> = evidence.as_ref().map(|e| e.0);
    insert_evidence_link(&mut *conn, space_id, rev_id, evidence).await?;

    let index_body = to_index_terms(&statement);
    sqlx::query("INSERT INTO search_documents (tenant_id, space_id, item_kind, item_id, body) VALUES (memtrace_ticket_tenant(), $1, 'assertion_revision', $2, $3)")
        .bind(space_id)
        .bind(rev_id)
        .bind(index_body)
        .execute(&mut *conn)
        .await?;

    if let Some(v) = precomputed_vec {
        let emb_profile = engine.embedder.profile().model_profile_id;
        upsert_embedding_row(&mut *conn, space_id, &emb_profile, "fact_text", rev_id, &statement, v, "assertion_revision").await?;
    }

    let payload_seed = format!("fact:{space_id}:{rev_id}:{incoming_aid}");
    let commit = commit_batch(
        conn, space_id, branch_meta.branch_id, &auth.principal_id, &auth.agent_id,
        &format!("assert {} ({})", spec.predicate_id, resolution.reason_code),
        &payload_seed, None, "assertion.write",
        &json!({"revision_id": rev_id, "assertion_id": incoming_aid, "reason_code": resolution.reason_code}),
        &events,
    )
    .await?;
    if let Some(ep_id) = ev_ep_id {
        record_branch_episode(conn, space_id, branch_meta.branch_id, ep_id, commit.local_seq).await?;
    }

    for (from_rev, to_rev) in link_pairs {
        if from_rev != to_rev {
            sqlx::query("INSERT INTO revision_links (tenant_id, space_id, from_revision_id, to_revision_id, link_type, created_by) VALUES (memtrace_ticket_tenant(), $1, $2, $3, 'SUPERSEDES', $4) ON CONFLICT DO NOTHING")
                .bind(space_id)
                .bind(from_rev)
                .bind(to_rev)
                .bind(&auth.principal_id)
                .execute(&mut *conn)
                .await?;
        }
    }

    if resolution.action == ConflictAction::PeerConflictDisputed {
        let conflict_id = Uuid::now_v7();
        sqlx::query("INSERT INTO conflict_sets (tenant_id, space_id, conflict_id, slot_id, status, policy_reason_code) VALUES (memtrace_ticket_tenant(), $1, $2, $3, 'open', $4)")
            .bind(space_id)
            .bind(conflict_id)
            .bind(slot_id)
            .bind(&resolution.reason_code)
            .execute(&mut *conn)
            .await?;
        sqlx::query("INSERT INTO conflict_members (tenant_id, space_id, conflict_id, revision_id, stance) VALUES (memtrace_ticket_tenant(), $1, $2, $3, 'proposed_value') ON CONFLICT DO NOTHING")
            .bind(space_id)
            .bind(conflict_id)
            .bind(rev_id)
            .execute(&mut *conn)
            .await?;
        for (aid_str, _) in &resolution.state_overrides {
            if let Ok(aid_uuid) = Uuid::parse_str(aid_str) {
                if let Some(ex) = existing.iter().find(|f| f.assertion_id == aid_uuid) {
                    sqlx::query("INSERT INTO conflict_members (tenant_id, space_id, conflict_id, revision_id, stance) VALUES (memtrace_ticket_tenant(), $1, $2, $3, 'incumbent_value') ON CONFLICT DO NOTHING")
                        .bind(space_id)
                        .bind(conflict_id)
                        .bind(ex.revision_id)
                        .execute(&mut *conn)
                        .await?;
                }
            }
        }
    }

    append_audit(&mut *conn, "remember.fact", Some(space_id), "assertion_revision", &rev_id.to_string(), &resolution.incoming_status, &json!({"predicate": spec.predicate_id})).await?;
    Ok(FactWriteOutcome { revision_id: rev_id, assertion_id: incoming_aid, commit, deduplicated: false, reason_code: resolution.reason_code })
}

impl Engine {
    pub async fn default_branch_of(&self, space_id: Uuid) -> SResult<Uuid> {
        let admin_pool = self.store.resolve_space_admin_pool(space_id).await?;
        let id: Option<Uuid> = sqlx::query_scalar("SELECT default_branch_id FROM spaces WHERE space_id=$1")
            .bind(space_id)
            .fetch_optional(&admin_pool)
            .await?
            .flatten();
        id.ok_or_else(|| StoreError::not_found(format!("space {space_id} not found")))
    }

    pub async fn resolve_branch_for_space(&self, auth: &AuthContext, space_id: Uuid, ref_name: Option<&str>, commit_id: Option<&str>) -> SResult<Uuid> {
        let cid = commit_id.and_then(|s| Uuid::parse_str(s).ok());
        let ref_owned = ref_name.map(str::to_string);
        self.store.run_space_tx(space_id, auth, |mut tx| {

            let ro = ref_owned.clone();
            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let meta = resolve_branch_ref(&mut *conn, space_id, ro.as_deref(), None, cid).await?;
                Ok(meta.branch_id)
            
    }).await;
    (tx, res)
})
}).await
    }

    pub async fn ensure_branch_write_access(&self, auth: &AuthContext, space_id: Uuid, branch_id: Uuid) -> SResult<()> {
        if self.ensure_space_access(auth, space_id, ScopeName::Write).await.is_ok() {
            return Ok(());
        }
        let admin_pool = self.store.resolve_space_admin_pool(space_id).await?;
        let owner: Option<String> = sqlx::query_scalar("SELECT owner_principal_id FROM branches WHERE tenant_id=$1 AND space_id=$2 AND branch_id=$3")
            .bind(auth.tenant_id)
            .bind(space_id)
            .bind(branch_id)
            .fetch_optional(&admin_pool)
            .await?
            .flatten();
        if owner.as_deref() == Some(auth.principal_id.as_str()) {
            self.ensure_space_access(auth, space_id, ScopeName::Read).await
        } else {
            Err(StoreError::space_forbidden(format!("caller lacks write access to branch {branch_id} in space {space_id}")))
        }
    }

    pub async fn load_mount_row(&self, auth: &AuthContext, mount_id: &str) -> SResult<(bool, Value)> {
        let mid = mount_id.to_string();
        let r = self.store.run_in_tenant_tx(auth, |mut tx| {

            let mid_c = mid.clone();
            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let row = sqlx::query("SELECT to_jsonb(m.*) AS j FROM mounts m WHERE mount_id=$1 AND revoked_at IS NULL AND expires_at > clock_timestamp()")
                    .bind(&mid_c)
                    .fetch_optional(&mut *conn)
                    .await?;
                Ok(row)
            
    }).await;
    (tx, res)
})
}).await?;
        match r {
            Some(row) => Ok((true, row.try_get::<Value, _>("j")?)),
            None => Ok((false, Value::Null)),
        }
    }

    pub async fn load_mount_profile_row(&self, auth: &AuthContext, mprof: &str) -> SResult<Option<Value>> {
        let mp = mprof.to_string();
        let r = self.store.run_in_tenant_tx(auth, |mut tx| {

            let mp_c = mp.clone();
            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let row = sqlx::query("SELECT to_jsonb(p.*) AS j FROM mount_profiles p WHERE mount_profile_id=$1 AND revoked_at IS NULL")
                    .bind(&mp_c)
                    .fetch_optional(&mut *conn)
                    .await?;
                Ok(row)
            
    }).await;
    (tx, res)
})
}).await?;
        match r {
            Some(row) => Ok(Some(row.try_get("j")?)),
            None => Ok(None),
        }
    }

    pub async fn resolve_mount_target(
        &self,
        auth: &AuthContext,
        input: &Value,
        for_write: bool,
    ) -> SResult<(Vec<(Uuid, Uuid)>, Option<std::collections::HashSet<ScopeName>>, Vec<String>)> {
        let mut warnings = Vec::new();
        let mut mount_scopes: Option<std::collections::HashSet<ScopeName>> = None;
        let mut pairs: Vec<(Uuid, Uuid)> = Vec::new();

        if let Some(mid) = input.get("mount_id").and_then(Value::as_str) {
            let (found, m) = self.load_mount_row(auth, mid).await?;
            if !found {
                return Err(StoreError::business("MTX-MOUNT-REVOKED", "mount not found, expired, revoked or belongs to another principal"));
            }
            let mmode = m.get("mode").and_then(Value::as_str).unwrap_or("live_ro").to_string();
            if for_write && matches!(mmode.as_str(), "live_ro" | "snapshot") {
                return Err(StoreError::business("MTX-MOUNT-READONLY", format!("mount mode {mmode} does not accept writes")));
            }
            let sid = Uuid::parse_str(m["space_id"].as_str().unwrap_or("")).map_err(|_| StoreError::internal("bad mount space_id"))?;
            let bid: Uuid = match m.get("branch_id").and_then(Value::as_str) {
                Some(b) => Uuid::parse_str(b).map_err(|_| StoreError::internal("bad mount branch_id"))?,
                None => self.default_branch_of(sid).await?,
            };
            if for_write {
                self.ensure_branch_write_access(auth, sid, bid).await?;
            } else {
                self.ensure_space_access(auth, sid, ScopeName::Read).await?;
            }
            pairs.push((sid, bid));
        } else if let Some(mp) = input.get("mount_profile_id").and_then(Value::as_str) {
            let profile = self.load_mount_profile_row(auth, mp).await?
                .ok_or_else(|| StoreError::business("MTX-MOUNT-REVOKED", "mount profile not found or not accessible"))?;
            let mut ms = std::collections::HashSet::new();
            for s in profile["allowed_scopes"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                if let Ok(sn) = s.parse::<ScopeName>() {
                    ms.insert(sn);
                }
            }
            mount_scopes = Some(ms);
            for entry in profile["spec"]["spaces"].as_array().into_iter().flatten() {
                let sid: Uuid = serde_json::from_value(entry["space_id"].clone()).map_err(|e| StoreError::invalid_params(e.to_string()))?;
                let mode = entry.get("mode").and_then(Value::as_str).unwrap_or("live_ro");
                if for_write && matches!(mode, "live_ro" | "snapshot") {
                    continue;
                }
                if !self.ensure_space_access(auth, sid, ScopeName::Read).await.is_ok() {
                    warnings.push(format!("skipped space {sid} due to missing memory:read on caller"));
                    continue;
                }
                if for_write {
                    let bid_hint = entry.get("branch_id").and_then(Value::as_str).map(str::to_string);
                    let bid = if let Some(bs) = bid_hint { Uuid::parse_str(&bs).unwrap_or(self.default_branch_of(sid).await?) } else { self.default_branch_of(sid).await? };
                    self.ensure_branch_write_access(auth, sid, bid).await?;
                    pairs.push((sid, bid));
                } else {
                    let bid = if let Some(bs) = entry.get("branch_id").and_then(Value::as_str) {
                        Uuid::parse_str(bs).map_err(|_| StoreError::invalid_params("invalid branch_id in mount profile"))?
                    } else {
                        let ref_name = entry.get("ref_name").and_then(Value::as_str);
                        let commit_s = entry.get("commit_id").and_then(Value::as_str);
                        self.resolve_branch_for_space(auth, sid, ref_name, commit_s).await?
                    };
                    pairs.push((sid, bid));
                }
            }
        } else if let Some(ids) = input.get("space_ids").and_then(Value::as_array).filter(|a| !a.is_empty()) {
            for v in ids {
                let sid: Uuid = serde_json::from_value(v.clone()).map_err(|_| StoreError::invalid_params("space_ids contains invalid uuid"))?;
                if !for_write {
                    self.ensure_space_access(auth, sid, ScopeName::Read).await?;
                } else {
                    self.ensure_space_access(auth, sid, ScopeName::Write).await?;
                }
                let bid = self.default_branch_of(sid).await?;
                pairs.push((sid, bid));
            }
        } else if let Some(sid_s) = input.get("space_id").and_then(Value::as_str) {
            let sid = Uuid::parse_str(sid_s).map_err(|_| StoreError::invalid_params("space_id invalid uuid"))?;
            let branch_id = if let Some(bid_s) = input.get("branch_id").and_then(Value::as_str) {
                Uuid::parse_str(bid_s).map_err(|_| StoreError::invalid_params("branch_id invalid uuid"))?
            } else {
                self.default_branch_of(sid).await?
            };
            if for_write {
                self.ensure_branch_write_access(auth, sid, branch_id).await?;
            } else {
                self.ensure_space_access(auth, sid, ScopeName::Read).await?;
            }
            pairs.push((sid, branch_id));
        } else {
            for sid in self.get_allowed_space_ids(auth).await? {
                let bid = self.default_branch_of(sid).await?;
                pairs.push((sid, bid));
            }
            if pairs.is_empty() {
                warnings.push("no accessible memory spaces matched".into());
            }
        }

        let mut dedup = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (s, b) in pairs {
            if seen.insert((s, b)) {
                dedup.push((s, b));
            }
        }
        Ok((dedup, mount_scopes, warnings))
    }

    pub async fn tool_remember(&self, auth: &AuthContext, input: &Value) -> SResult<Value> {
        auth.require_scope(ScopeName::Write)?;
        let kind = input.get("kind").and_then(Value::as_str).unwrap_or("episode").to_string();
        let dry_run = input.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
        let sync = input.get("sync").and_then(Value::as_str).unwrap_or("raw").to_string();
        let raw_content = input.get("content").and_then(Value::as_str).unwrap_or("");
        let (clean, had_secret) = redact_secrets(&sanitize_text(raw_content));

        let pairs = self.resolve_mount_target(auth, input, true).await?;
        if pairs.0.is_empty() {
            return Err(StoreError::invalid_params("no target space/mount for write"));
        }
        let (space_id, branch_id) = pairs.0[0];

        if !dry_run {
            self.ensure_branch_write_access(auth, space_id, branch_id).await?;
        }

        let scope_key = format!("space:{space_id}:remember");
        let idem_key = input.get("idempotency_key").and_then(Value::as_str).map(str::to_string);
        let req_hash = sha_tag(&serde_json::to_vec(input).unwrap_or_default());
        let reference_time = input.get("reference_time").and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc)).unwrap_or_else(Utc::now);
        let source_kind_str = input.get("source_kind").and_then(Value::as_str).unwrap_or("peer_agent").to_string();
        let source_kind = source_kind_str.parse::<SourceKind>().unwrap_or(SourceKind::PeerAgent);
        let trust_tier = default_source_trust_tier(source_kind).as_str().to_string();
        let modality = input.get("modality").and_then(Value::as_str).unwrap_or("actual").to_string();
        let polarity = input.get("polarity").and_then(Value::as_str).unwrap_or("positive").to_string();
        let (write_sensitivity, write_retention_until) = memtrace_core::memory_policy::remember_sensitivity_and_retention(input).map_err(StoreError::invalid_params)?;

        let (occ_from, occ_to, time_precision) = if let Some(iv) = input.get("occurred_during") {
            let f = iv.get("from").and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc)).unwrap_or(reference_time);
            let t = iv.get("to").and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc));
            (f, t, "instant".to_string())
        } else {
            (reference_time, None, "instant".to_string())
        };

        if dry_run {
            return Ok(json!({
                "status": "dry_run",
                "deduplicated": false,
                "proposed_diff": [{"kind": kind, "space_id": space_id, "branch_id": branch_id, "content_preview": clean.chars().take(200).collect::<String>()}],
                "warnings": if had_secret { vec!["secret material redacted"] } else { vec![] },
            }));
        }

        let session_id = input.get("session_id").and_then(Value::as_str).map(str::to_string);
        let time_zone = input.get("time_zone").and_then(Value::as_str).map(str::to_string);
        let subject_ids_in: Vec<String> = input.get("subject_ids").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();

        if kind == "block" {
            return self.remember_context_block_mcp(auth, space_id, branch_id, input, &clean).await;
        }

        if kind == "episode" {
            let ep_in = EpisodeInput {
                content_text: clean.clone(), session_id: session_id.clone(), experiencer_id: auth.agent_id.clone(),
                subject_ids: subject_ids_in, source_kind: source_kind.as_str().into(), trust_tier: trust_tier.clone(),
                modality, polarity, reference_time, occurred_from: occ_from, occurred_to: occ_to,
                time_precision: time_precision.clone(), time_zone: time_zone.clone(), time_text: None, import_batch_id: None,
                sensitivity: write_sensitivity.clone(), retention_until: write_retention_until,
            };
            let vectors = self.embedder.embed(std::slice::from_ref(&clean)).await?;
            let ep_vec = vectors.into_iter().next();
            let emb_prof = self.embedder.profile().model_profile_id;
            let idem_none = idem_key.is_none();
            let idem_k_ep = idem_key.clone();
            let scope_k_ep = scope_key.clone();
            let req_h_ep = req_hash.clone();

            let mut final_out = self.store.run_space_tx(space_id, auth, move |mut tx| {

                
                
                
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                    if let Some(k) = &idem_k_ep {
                        if let Some(prev) = Self::claim_idem_in_conn(conn, &scope_k_ep, k, &req_h_ep).await? {
                            return Ok(prev);
                        }
                    }
                    if idem_none {
                        let ch = sha_tag(ep_in.content_text.as_bytes());
                        let dup: Option<Uuid> = sqlx::query_scalar(
                            "SELECT episode_id FROM episodes WHERE space_id=$1 AND experiencer_id=$2 AND content_sha256=$3 AND erased_at IS NULL AND created_at > clock_timestamp() - interval '5 minutes' ORDER BY created_at DESC LIMIT 1",
                        ).bind(space_id).bind(&ep_in.experiencer_id).bind(&ch).fetch_optional(&mut *conn).await?;
                        if let Some(dup_ep) = dup {
                            return Ok(json!({"status": "duplicate_ignored", "deduplicated": true, "episode_id": dup_ep}));
                        }
                    }
                    let (ep_id, _ch, _, _) = insert_episode_row(&mut *conn, space_id, &ep_in).await?;
                    if let Some(v) = &ep_vec {
                        upsert_embedding_row(&mut *conn, space_id, &emb_prof, "episode_summary", ep_id, &ep_in.content_text, v, "episode").await?;
                    }
                    let commit = commit_batch(
                        conn, space_id, branch_id, &auth.principal_id, &auth.agent_id, "append episode",
                        &format!("episode:{ep_id}"), None, "episode.append", &json!({"episode_id": ep_id}), &[],
                    ).await?;
                    record_branch_episode(conn, space_id, branch_id, ep_id, commit.local_seq).await?;
                    let job_id = Uuid::now_v7();
                    sqlx::query("INSERT INTO jobs (tenant_id, space_id, job_id, kind, dedupe_key, input, max_attempts) VALUES (memtrace_ticket_tenant(), $1, $2, 'extract_episode', $3, $4, 5) ON CONFLICT DO NOTHING")
                        .bind(space_id).bind(job_id).bind(format!("extract:{ep_id}")).bind(json!({"episode_id": ep_id, "branch_id": branch_id}))
                        .execute(&mut *conn).await?;
                    append_audit(&mut *conn, "remember.episode", Some(space_id), "episode", &ep_id.to_string(), "committed", input).await?;
                    let mut o = json!({
                        "status": "committed", "deduplicated": false, "episode_id": ep_id,
                        "commit_id": commit.commit_id, "space_seq": commit.space_seq, "job_id": job_id,
                    });
                    if had_secret {
                        o["warnings"] = json!(["secret material redacted from stored text"]);
                    }
                    Self::finish_idem_in_conn(conn, &scope_k_ep, idem_k_ep.as_deref(), &o).await?;
                    Ok(o)
                
    }).await;
    (tx, res)
})
}).await?;

            if sync == "extracted" && final_out.get("deduplicated").and_then(Value::as_bool) != Some(true) {
                if let Some(ep_id_s) = final_out.get("episode_id").and_then(Value::as_str).map(str::to_string) {
                    if let Ok(ep_id) = Uuid::parse_str(&ep_id_s) {
                        let fut = self.extract_episode_now(auth, space_id, branch_id, ep_id);
                        match tokio::time::timeout(std::time::Duration::from_millis(self.config.extracted_wait_ms.max(500)), fut).await {
                            Ok(Ok(_)) => {}
                            Ok(Err(e)) => {
                                let msg: String = e.message.chars().take(200).collect();
                                final_out["warnings"] = json!([format!("inline extraction failed ({}), job left for background retry: {}", e.code, msg)]);
                            }
                            Err(_) => {
                                final_out["warnings"] = json!(["extraction still running asynchronously; poll via memtrace_inspect"]);
                            }
                        }
                    }
                }
            }

            return Ok(final_out);
        }

        if kind == "fact" {
            let fact = input.get("fact").cloned().ok_or_else(|| StoreError::invalid_params("kind=fact requires fact object"))?;
            let sid_str = fact.get("subject_entity_id").and_then(Value::as_str).ok_or_else(|| StoreError::invalid_params("fact.subject_entity_id required"))?;
            let subject_entity_id = Uuid::parse_str(sid_str).map_err(|_| StoreError::invalid_params("fact.subject_entity_id invalid uuid"))?;
            let predicate_id = fact.get("predicate_id").and_then(Value::as_str).unwrap_or("").to_string();
            let object_entity_id = fact.get("object_entity_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
            let object_value = fact.get("object_value").cloned().filter(|v| !v.is_null());
            let scope = input.get("scope").cloned().unwrap_or(json!({}));
            let valid_during = fact.get("valid_during");
            let explicit_time_anchor = input.get("reference_time").is_some() || valid_during.is_some();
            let valid_from = valid_during.and_then(|v| v.get("from")).and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc)).unwrap_or(reference_time);
            let valid_to = valid_during.and_then(|v| v.get("to")).and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc));
            let confidence = fact.get("confidence").and_then(Value::as_f64).unwrap_or(0.9);
            let expected_revision_id = fact.get("expected_revision_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());

            let stmt_for_vec = format!("{clean} {predicate_id}");
            let vecs = self.embedder.embed(&[stmt_for_vec]).await?;
            let pre_vec = vecs.into_iter().next();

            let ep_in = EpisodeInput {
                content_text: clean.clone(), session_id, experiencer_id: auth.agent_id.clone(), subject_ids: vec![subject_entity_id.to_string()],
                source_kind: source_kind.as_str().into(), trust_tier: trust_tier.clone(), modality: modality.clone(), polarity: polarity.clone(),
                reference_time, occurred_from: occ_from, occurred_to: occ_to, time_precision: time_precision.clone(), time_zone, time_text: None, import_batch_id: None,
                sensitivity: write_sensitivity.clone(), retention_until: write_retention_until,
            };

            let idem_k_f = idem_key.clone();
            let scope_k_f = scope_key.clone();
            let req_h_f = req_hash.clone();
            let out = self.store.run_space_tx(space_id, auth, move |mut tx| {

                
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                    if let Some(k) = &idem_k_f {
                        if let Some(prev) = Self::claim_idem_in_conn(conn, &scope_k_f, k, &req_h_f).await? {
                            return Ok(prev);
                        }
                    }
                    let branch_meta = load_branch_meta(&mut *conn, space_id, branch_id).await?;
                    let (ep_id, content_hash, _, span_e) = insert_episode_row(&mut *conn, space_id, &ep_in).await?;
                    let spec = FactWriteSpec {
                        subject_entity_id, predicate_id, object_entity_id, object_value,
                        scope, valid_from, valid_to, time_precision,
                        modality, polarity, confidence, trust_tier,
                        source_kind: source_kind_str, epistemic_origin: "stated".into(),
                        reference_time, assertion_id: None, assertion_statement: clean.clone(),
                        expected_revision_id, explicit_user_correction: false,
                        explicit_time_anchor,
                    };
                    let res = write_fact_in_tx(self, &mut *conn, space_id, &branch_meta, auth, &spec, Some((ep_id, Some(0), Some(span_e), Some(content_hash))), pre_vec.as_deref(), None).await?;
                    let mut o = json!({
                        "status": if res.deduplicated { "duplicate_ignored" } else { "committed" },
                        "deduplicated": res.deduplicated, "commit_id": res.commit.commit_id,
                        "space_seq": res.commit.space_seq,
                        "proposed_diff": [{"revision_id": res.revision_id, "assertion_id": res.assertion_id, "reason_code": res.reason_code}],
                    });
                    if had_secret {
                        o["warnings"] = json!(["secret material redacted"]);
                    }
                    Self::finish_idem_in_conn(conn, &scope_k_f, idem_k_f.as_deref(), &o).await?;
                    Ok(o)
                
    }).await;
    (tx, res)
})
}).await?;

            return Ok(out);
        }

        // kind == "rule" -> candidate/quarantined + approval proposal, never auto-active.
        let lower_c = clean.to_lowercase();
        let risk_tier = if ["发送", "外发", "转账", "删除", "执行", "send", "email", "delete", "transfer", "curl", "shell"].iter().any(|k| lower_c.contains(k)) {
            "external_comm"
        } else {
            "read_only"
        };
        let init_status = if trust_tier == "external_untrusted" { "quarantined" } else { "candidate" };
        let name = format!("rule-{}", &sha_tag(clean.as_bytes())[7..15]);
        let idem_k_r = idem_key.clone();
        let scope_k_r = scope_key.clone();
        let req_h_r = req_hash.clone();
        let out = self.store.run_space_tx(space_id, auth, move |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                if let Some(k) = &idem_k_r {
                    if let Some(prev) = Self::claim_idem_in_conn(conn, &scope_k_r, k, &req_h_r).await? {
                        return Ok(prev);
                    }
                }
                let branch_meta = load_branch_meta(&mut *conn, space_id, branch_id).await?;
                let (ep_id, _, _, _) = insert_episode_row(&mut *conn, space_id, &EpisodeInput {
                    content_text: clean.clone(), session_id, experiencer_id: auth.agent_id.clone(), subject_ids: vec![], source_kind: source_kind_str,
                    trust_tier: trust_tier.clone(), modality, polarity, reference_time, occurred_from: occ_from, occurred_to: occ_to,
                    time_precision, time_zone, time_text: None, import_batch_id: None,
                    sensitivity: write_sensitivity.clone(), retention_until: write_retention_until,
                }).await?;
                let existing_proc: Option<Uuid> = sqlx::query_scalar("SELECT procedure_id FROM procedures WHERE space_id=$1 AND name=$2")
                    .bind(space_id).bind(&name).fetch_optional(&mut *conn).await?;
                let proc_id = match existing_proc {
                    Some(id) => id,
                    None => {
                        let id = Uuid::now_v7();
                        sqlx::query("INSERT INTO procedures (tenant_id, space_id, procedure_id, name) VALUES (memtrace_ticket_tenant(), $1, $2, $3)")
                            .bind(space_id).bind(id).bind(&name).execute(&mut *conn).await?;
                        id
                    }
                };
                let pv_id = Uuid::now_v7();
                let ver_seq: i32 = sqlx::query_scalar("SELECT COALESCE(MAX(version_seq), 0) + 1 FROM procedure_versions WHERE space_id=$1 AND procedure_id=$2")
                    .bind(space_id).bind(proc_id).fetch_one(&mut *conn).await?;
                let rule_json = json!({"condition": "经晋升审批后生效", "instruction": clean.clone(), "boundary": "未晋升前不作为活跃策略执行"});
                sqlx::query(
                    "INSERT INTO procedure_versions (tenant_id, space_id, procedure_version_id, procedure_id, version_seq, name, display_description, kind, status, risk_tier, origin_trust_tier, target_role, rule, valid_from, created_by, derived_from_episode_ids)
                     VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, 'rule', $7, $8, $9, 'any', $10, $11, $12, ARRAY[$13])",
                )
                .bind(space_id).bind(pv_id).bind(proc_id).bind(ver_seq).bind(&name).bind(&clean)
                .bind(init_status).bind(risk_tier).bind(&trust_tier)
                .bind(&rule_json)
                .bind(reference_time).bind(&auth.principal_id).bind(ep_id)
                .execute(&mut *conn).await?;
                let idx_body = crate::search_text::to_index_terms(&format!("{name} {clean} {rule_json}"));
                sqlx::query(
                    "INSERT INTO search_documents (tenant_id, space_id, item_kind, item_id, body)
                     VALUES (memtrace_ticket_tenant(), $1, 'procedure_version', $2, $3)
                     ON CONFLICT (tenant_id, space_id, item_kind, item_id) DO UPDATE SET body=EXCLUDED.body, updated_at=clock_timestamp()",
                )
                .bind(space_id).bind(pv_id).bind(&idx_body)
                .execute(&mut *conn).await?;

                let proposal_id = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO proposals (tenant_id, space_id, proposal_id, kind, status, target_branch_id, base_commit_id, payload, created_by)
                     VALUES (memtrace_ticket_tenant(), $1, $2, 'activate_rule', 'pending', $3, $4, $5, $6)",
                )
                .bind(space_id).bind(proposal_id).bind(branch_id).bind(branch_meta.head_commit_id)
                .bind(json!({"procedure_version_id": pv_id, "procedure_id": proc_id}))
                .bind(&auth.principal_id)
                .execute(&mut *conn).await?;

                let commit = commit_batch(&mut *conn, space_id, branch_id, &auth.principal_id, &auth.agent_id, "propose rule candidate", &pv_id.to_string(), None, "rule.propose", &json!({"procedure_version_id": pv_id, "proposal_id": proposal_id}), &[]).await?;
                record_branch_episode(conn, space_id, branch_id, ep_id, commit.local_seq).await?;
                append_audit(&mut *conn, "remember.rule", Some(space_id), "procedure_version", &pv_id.to_string(), init_status, input).await?;
                let out = json!({
                    "status": if init_status == "quarantined" { "quarantined" } else { "proposed" },
                    "deduplicated": false, "proposal_id": proposal_id, "commit_id": commit.commit_id,
                    "space_seq": commit.space_seq, "proposed_diff": [{"procedure_version_id": pv_id, "status": init_status}],
                });
                Self::finish_idem_in_conn(conn, &scope_k_r, idem_k_r.as_deref(), &out).await?;
                Ok(out)
            
    }).await;
    (tx, res)
})
}).await?;
        Ok(out)
    }


pub(crate) async fn claim_idem_in_conn(conn: &mut sqlx::PgConnection, scope_key: &str, key: &str, req_hash: &str) -> SResult<Option<Value>> {
    let ins = sqlx::query("INSERT INTO idempotency_keys (tenant_id, scope_key, idempotency_key, request_hash, result, expires_at) VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, clock_timestamp() + interval '24 hours') ON CONFLICT (tenant_id, scope_key, idempotency_key) DO NOTHING")
        .bind(scope_key).bind(key).bind(req_hash).bind(json!({"_in_progress": true}))
        .execute(&mut *conn).await?;
    if ins.rows_affected() == 1 {
        return Ok(None);
    }
    let row = sqlx::query("SELECT request_hash, result FROM idempotency_keys WHERE scope_key=$1 AND idempotency_key=$2")
        .bind(scope_key).bind(key).fetch_optional(&mut *conn).await?;
    if let Some(r) = row {
        let stored_hash: String = r.try_get("request_hash")?;
        if stored_hash != req_hash {
            return Err(StoreError::business("MTX-IDEMPOTENCY-KEY-REUSED", "idempotency_key reused with different request payload"));
        }
        let mut prev: Value = r.try_get("result")?;
        if let Some(obj) = prev.as_object_mut() {
            obj.remove("_in_progress");
            obj.insert("deduplicated".into(), Value::Bool(true));
        }
        return Ok(Some(prev));
    }
    Err(StoreError::business("MTX-IDEMPOTENCY-RETRY", "idempotency record concurrently removed; retry request"))
}

pub(crate) async fn finish_idem_in_conn(conn: &mut sqlx::PgConnection, scope_key: &str, key: Option<&str>, result: &Value) -> SResult<()> {
    if let Some(k) = key {
        sqlx::query("UPDATE idempotency_keys SET result=$3, commit_id=$4 WHERE scope_key=$1 AND idempotency_key=$2")
            .bind(scope_key).bind(k).bind(result)
            .bind(result.get("commit_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()))
            .execute(&mut *conn).await?;
    }
    Ok(())
}

    pub async fn tool_correct(&self, auth: &AuthContext, input: &Value) -> SResult<Value> {
        let mode = input.get("mode").and_then(Value::as_str).unwrap_or("invalidate").to_string();
        let target_kind = input.get("target_kind").and_then(Value::as_str).unwrap_or("assertion").to_string();
        match mode.as_str() {
            "erase" => auth.require_scope(ScopeName::Erase)?,
            _ => auth.require_scope(ScopeName::Write)?,
        }
        if target_kind == "procedure" && mode != "erase" {
            auth.require_scope(ScopeName::Policy)?;
        }

        let pairs = self.resolve_mount_target(auth, input, true).await?;
        let (space_id, branch_id) = *pairs.0.first().ok_or_else(|| StoreError::invalid_params("space_id required for correct"))?;

        if target_kind == "episode" && mode == "erase" {
            let item_id = input.get("item_id").and_then(Value::as_str).ok_or_else(|| StoreError::invalid_params("item_id required for episode erase"))?;
            let ep_id = Uuid::parse_str(item_id).map_err(|_| StoreError::invalid_params("item_id must be uuid"))?;
            let out = self.erase_episodes_with_closure(auth, space_id, branch_id, &[ep_id]).await?;
            return Ok(json!({"status": "applied", "commit_id": out.commit_id}));
        }

        if target_kind == "context_block" {
            if mode != "erase" {
                return Err(StoreError::invalid_params("context_block correction only supports mode='erase'"));
            }
            let item_id_s = input.get("item_id").and_then(Value::as_str).ok_or_else(|| StoreError::invalid_params("item_id required for context_block erase"))?;
            let bid = Uuid::parse_str(item_id_s).map_err(|_| StoreError::invalid_params("item_id must be uuid"))?;
            let idem_key = input.get("idempotency_key").and_then(Value::as_str).map(str::to_string);
            return self.erase_context_block_mcp(auth, space_id, branch_id, bid, idem_key).await;
        }

        if target_kind == "entity" {
            if mode != "merge" && mode != "unmerge" {
                return Err(StoreError::invalid_params("entity correction only supports mode='merge' or mode='unmerge'"));
            }
            let item_id_s = input.get("item_id").and_then(Value::as_str).ok_or_else(|| StoreError::invalid_params("item_id required for entity merge/unmerge"))?;
            let eid = Uuid::parse_str(item_id_s).map_err(|_| StoreError::invalid_params("item_id must be uuid"))?;
            let target_uid = input.get("target_entity_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
            let reason = input.get("reason").and_then(Value::as_str).unwrap_or("");
            return self.correct_entity_merge_mcp(auth, space_id, branch_id, eid, target_uid, &mode, reason).await;
        }

        if target_kind == "source" {
            if mode == "erase" {
                let selector = input.get("selector").cloned().unwrap_or_else(|| json!({}));
                let ep_ids = self.resolve_source_selector_episodes(auth, space_id, &selector).await?;
                let out = self.erase_episodes_with_closure(auth, space_id, branch_id, &ep_ids).await?;
                return Ok(json!({"status": "applied", "commit_id": out.commit_id}));
            }
            let selector = input.get("selector").cloned().unwrap_or(json!({}));
            let out = self.revoke_source_in_branch(auth, space_id, branch_id, &selector, &mode).await?;
            return Ok(out);
        }

        let item_id_s = input.get("item_id").and_then(Value::as_str).ok_or_else(|| StoreError::invalid_params("item_id required"))?;
        let item_id = Uuid::parse_str(item_id_s).map_err(|_| StoreError::invalid_params("item_id must be uuid"))?;

        if target_kind == "procedure" {
            let new_status = match mode.as_str() {
                "invalidate" | "supersede" => "deprecated",
                "erase" => "rejected",
                "restore" => "active",
                _ => "quarantined",
            };
            if new_status == "active" {
                auth.require_scope(ScopeName::Policy)?;
            }
            let out = self.store.run_space_tx(space_id, auth, |mut tx| {

                
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                    let act_json = json!({
                        "mode": "user_approval",
                        "approved_by": auth.principal_id,
                        "approved_at": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                        "explicit_risk_review": true,
                    });
                    let n = sqlx::query("UPDATE procedure_versions SET status=$3, activation = CASE WHEN $3='active' THEN $4 ELSE activation END WHERE space_id=$1 AND (procedure_version_id=$2 OR procedure_id=$2)")
                        .bind(space_id).bind(item_id).bind(new_status).bind(&act_json).execute(&mut *conn).await?;
                    if n.rows_affected() == 0 {
                        return Err(StoreError::not_found("procedure version not found"));
                    }
                    let commit = commit_batch(&mut *conn, space_id, branch_id, &auth.principal_id, &auth.agent_id, "procedure status change", &item_id.to_string(), None, "procedure.correct", &json!({"target": item_id, "mode": mode}), &[]).await?;
                    append_audit(&mut *conn, "correct.procedure", Some(space_id), "procedure_version", &item_id.to_string(), "applied", input).await?;
                    Ok(json!({"status": "applied", "commit_id": commit.commit_id}))
                
    }).await;
    (tx, res)
})
}).await?;
            return Ok(out);
        }

        // assertion target
        let lookup = self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let row = sqlx::query("SELECT assertion_id, revision_id FROM assertion_revisions WHERE space_id=$1 AND (revision_id=$2 OR assertion_id=$2) ORDER BY created_at DESC LIMIT 1")
                    .bind(space_id).bind(item_id).fetch_optional(&mut *conn).await?;
                Ok(row)
            
    }).await;
    (tx, res)
})
}).await?;
        let Some(lrow) = lookup else { return Err(StoreError::not_found("assertion not found")) };
        let assertion_id: Uuid = lrow.try_get("assertion_id")?;

        if mode == "invalidate" || mode == "restore" {
            let out = self.store.run_space_tx(space_id, auth, |mut tx| {

                
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                    let (rid_opt, st): (Option<Uuid>, String) = if mode == "invalidate" {
                        (None, "retracted".into())
                    } else {
                        let latest_rev: Uuid = sqlx::query_scalar("SELECT revision_id FROM assertion_revisions WHERE space_id=$1 AND assertion_id=$2 ORDER BY created_at DESC LIMIT 1")
                            .bind(space_id).bind(assertion_id).fetch_one(&mut *conn).await?;
                        (Some(latest_rev), "active".into())
                    };
                    let commit = commit_batch(&mut *conn, space_id, branch_id, &auth.principal_id, &auth.agent_id, &format!("correct {mode}"), &item_id.to_string(), None, &format!("assertion.{mode}"), &json!({"assertion_id": assertion_id}), &[BranchEventSpec { assertion_id, revision_id: rid_opt, state: st }]).await?;
                    append_audit(&mut *conn, "correct.assertion", Some(space_id), "assertion", &assertion_id.to_string(), "applied", input).await?;
                    Ok(json!({"status": "applied", "commit_id": commit.commit_id, "revision_id": rid_opt}))
                
    }).await;
    (tx, res)
})
}).await?;
            return Ok(out);
        }

        // mode == "correct" or "supersede" with replacement
        let repl = input.get("replacement").cloned().unwrap_or(json!({}));
        let cur_facts = self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                query_visible_facts(&mut *conn, space_id, branch_id, i64::MAX / 2, Utc::now(), true, &[], &[]).await
            
    }).await;
    (tx, res)
})
}).await.unwrap_or_default();
        let _ = cur_facts;

        let cur_row = self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                sqlx::query("SELECT to_jsonb(r.*) AS j FROM assertion_revisions r WHERE space_id=$1 AND assertion_id=$2 ORDER BY created_at DESC LIMIT 1")
                    .bind(space_id).bind(assertion_id).fetch_optional(&mut *conn).await?
                    .map(|r| r.try_get::<Value, _>("j")).transpose().map_err(StoreError::from)
            
    }).await;
    (tx, res)
})
}).await?.ok_or_else(|| StoreError::not_found("assertion revision not found"))?;

        let subject_entity_id: Uuid = serde_json::from_value(cur_row["subject_entity_id"].clone()).map_err(|e| StoreError::internal(e.to_string()))?;
        let predicate_id = repl.get("predicate_id").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| cur_row["predicate_id"].as_str().unwrap_or("likes").to_string());
        let object_entity_id = repl.get("object_entity_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()).or_else(|| cur_row.get("object_entity_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()));
        let object_value = repl.get("object_value").cloned().filter(|v| !v.is_null()).or_else(|| cur_row.get("object_value").cloned().filter(|v| !v.is_null()));
        let scope = repl.get("scope").cloned().unwrap_or_else(|| cur_row.get("scope").cloned().unwrap_or(json!({})));
        let valid_from = repl.get("valid_during").and_then(|v| v.get("from")).and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc))
            .or_else(|| chrono::DateTime::parse_from_rfc3339(cur_row["valid_from"].as_str().unwrap_or("")).map(|d| d.with_timezone(&Utc)).ok()).unwrap_or_else(Utc::now);
        let valid_to = repl.get("valid_during").and_then(|v| v.get("to")).and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc));
        let exp_rev = input.get("expected_revision_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()).or_else(|| cur_row.get("revision_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()));
        let stmt = repl.get("content").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| format!("{subject_entity_id} {predicate_id}"));

        let vecs = self.embedder.embed(std::slice::from_ref(&stmt)).await?;
        let pv = vecs.into_iter().next();

        let out = self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let bm = load_branch_meta(&mut *conn, space_id, branch_id).await?;
                let spec = FactWriteSpec {
                    subject_entity_id, predicate_id, object_entity_id, object_value, scope, valid_from, valid_to,
                    time_precision: "instant".into(), modality: "actual".into(), polarity: "positive".into(), confidence: 1.0,
                    trust_tier: "owner_verified".into(), source_kind: "user_direct".into(), epistemic_origin: "corrected".into(),
                    reference_time: Utc::now(), assertion_id: Some(assertion_id), assertion_statement: stmt,
                    expected_revision_id: exp_rev, explicit_user_correction: true, explicit_time_anchor: true,
                };
                let r = write_fact_in_tx(self, &mut *conn, space_id, &bm, auth, &spec, None, pv.as_deref(), None).await?;
                Ok(json!({"status": "applied", "revision_id": r.revision_id, "commit_id": r.commit.commit_id}))
            
    }).await;
    (tx, res)
})
}).await?;
        Ok(out)
    }

    pub async fn revoke_source_in_branch(&self, auth: &AuthContext, space_id: Uuid, branch_id: Uuid, selector: &Value, mode: &str) -> SResult<Value> {
        let ep_sel: Option<Uuid> = selector.get("source_episode_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
        let sess_sel: Option<String> = selector.get("session_id").and_then(Value::as_str).map(str::to_string);
        let is_restore = mode == "restore";

        let out = self.store.run_space_tx(space_id, auth, |mut tx| {

            let ss = sess_sel.clone();
            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let eps = sqlx::query("SELECT episode_id FROM episodes WHERE space_id=$1 AND ($2::uuid IS NULL OR episode_id=$2) AND ($3::text IS NULL OR session_id=$3)")
                    .bind(space_id).bind(ep_sel).bind(&ss).fetch_all(&mut *conn).await?;
                let ep_ids: Vec<Uuid> = eps.iter().map(|r| r.get("episode_id")).collect();
                if ep_ids.is_empty() {
                    return Err(StoreError::not_found("no episodes matched source selector"));
                }

                let rev_rows = sqlx::query("SELECT DISTINCT revision_id FROM evidence_links WHERE space_id=$1 AND episode_id = ANY($2)")
                    .bind(space_id).bind(&ep_ids).fetch_all(&mut *conn).await?;
                let rev_ids: Vec<Uuid> = rev_rows.iter().map(|r| r.get("revision_id")).collect();
                if rev_ids.is_empty() {
                    let commit = commit_batch(&mut *conn, space_id, branch_id, &auth.principal_id, &auth.agent_id, "revoke source (no dependent revisions)", &format!("revoke-src:{}", Uuid::now_v7()), None, "source.invalidate", selector, &[]).await?;
                    return Ok(json!({"status": "applied", "commit_id": commit.commit_id}));
                }

                // For each affected revision, count independent root episodes outside revoked set.
                let mut events = Vec::new();
                let mut first_rev = None;
                for rid in &rev_ids {
                    let others: i64 = sqlx::query_scalar("SELECT count(DISTINCT episode_id) FROM evidence_links WHERE space_id=$1 AND revision_id=$2 AND NOT (episode_id = ANY($3))")
                        .bind(space_id).bind(rid).bind(&ep_ids).fetch_one(&mut *conn).await?;
                    let arow = sqlx::query("SELECT assertion_id, revision_id FROM assertion_revisions WHERE space_id=$1 AND revision_id=$2")
                        .bind(space_id).bind(rid).fetch_optional(&mut *conn).await?;
                    if let Some(ar) = arow {
                        let aid: Uuid = ar.try_get("assertion_id")?;
                        if is_restore {
                            events.push(BranchEventSpec { assertion_id: aid, revision_id: Some(*rid), state: "active".into() });
                            if first_rev.is_none() { first_rev = Some(*rid); }
                        } else if others == 0 {
                            events.push(BranchEventSpec { assertion_id: aid, revision_id: None, state: "retracted".into() });
                            if first_rev.is_none() { first_rev = Some(*rid); }
                        }
                    }
                }

                // Quarantine procedures derived from revoked source episodes.
                sqlx::query(
                    "UPDATE procedure_versions SET status = CASE WHEN status='active' THEN 'deprecated' ELSE 'quarantined' END
                     WHERE space_id=$1 AND (derived_from_episode_ids && $2) AND status NOT IN ('rejected')",
                )
                .bind(space_id).bind(&ep_ids).execute(&mut *conn).await?;

                let commit = commit_batch(&mut *conn, space_id, branch_id, &auth.principal_id, &auth.agent_id, "revoke source lineage", &format!("src:{}", Uuid::now_v7()), None, "source.invalidate", &json!({"episode_ids": ep_ids, "affected_revisions": rev_ids.len()}), &events).await?;
                let _recomputed_profiles = crate::memory_control::run_profile_cleanup_in_tx(&mut *conn, space_id, Some(branch_id), &rev_ids).await?;
                if !is_restore {
                    let mut target_strings: std::collections::HashSet<String> = ep_ids.iter().map(ToString::to_string).collect();
                    for r in &rev_ids { target_strings.insert(r.to_string()); }
                    let _rejected = crate::memory_control::reject_stale_proposals_in_tx(&mut *conn, space_id, &target_strings).await?;
                }
                append_audit(&mut *conn, "correct.source", Some(space_id), "episode_source", &format!("{} eps", ep_ids.len()), "applied", selector).await?;
                let mut o = json!({"status": "applied", "commit_id": commit.commit_id});
                if let Some(fr) = first_rev {
                    o["revision_id"] = json!(fr);
                }
                Ok(o)
            
    }).await;
    (tx, res)
})
}).await?;
        Ok(out)
    }

    fn cache_cipher(&self) -> SResult<XChaCha20Poly1305> {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&self.store.ticket_key).map_err(|e| StoreError::internal(e.to_string()))?;
        mac.update(b"memtrace-inference-cache-key-v1");
        let key = mac.finalize().into_bytes();
        <XChaCha20Poly1305 as KeyInit>::new_from_slice(&key).map_err(|e| StoreError::internal(e.to_string()))
    }

    pub async fn extract_episode_now(&self, auth: &AuthContext, space_id: Uuid, branch_id: Uuid, episode_id: Uuid) -> SResult<usize> {
        self.extract_episode_inner(auth, space_id, branch_id, episode_id, true).await
    }

    pub(crate) async fn extract_episode_for_job(&self, auth: &AuthContext, space_id: Uuid, branch_id: Uuid, episode_id: Uuid) -> SResult<usize> {
        self.extract_episode_inner(auth, space_id, branch_id, episode_id, false).await
    }

    async fn extract_episode_inner(&self, auth: &AuthContext, space_id: Uuid, branch_id: Uuid, episode_id: Uuid, mark_jobs_done: bool) -> SResult<usize> {
        let row_info = self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let row = sqlx::query("SELECT content, source_kind, trust_tier, modality, polarity, reference_time, time_precision, experiencer_id FROM episodes WHERE space_id=$1 AND episode_id=$2 AND erased_at IS NULL")
                    .bind(space_id).bind(episode_id).fetch_optional(&mut *conn).await?;
                Ok(row)
            
    }).await;
    (tx, res)
})
}).await?;
        let Some(row) = row_info else { return Ok(0) };
        let text = row.try_get::<Option<Value>, _>("content")?
            .and_then(|c| c.get("inline_text").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default();
        if text.is_empty() {
            return Ok(0);
        }
        let source_kind = row.try_get::<String, _>("source_kind")?;
        let trust_tier = row.try_get::<String, _>("trust_tier")?;
        let modality = row.try_get::<String, _>("modality")?;
        let polarity = row.try_get::<String, _>("polarity")?;
        let reference_time = row.try_get::<DateTime<Utc>, _>("reference_time")?;
        let time_precision = row.try_get::<String, _>("time_precision")?;
        let experiencer_id = row.try_get::<String, _>("experiencer_id")?;

        let cache_key = sha_tag(format!("{}|{}|{}", sha_tag(text.as_bytes()), self.llm.model_snapshot(), "schema-v2").as_bytes());
        let ck = cache_key.clone();
        let cached_ct: Option<(Vec<u8>, Vec<u8>)> = self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let r = sqlx::query("SELECT ciphertext, nonce FROM inference_cache WHERE cache_key=$1 AND expires_at > clock_timestamp()")
                    .bind(&ck).fetch_optional(&mut *conn).await?;
                match r {
                    Some(row) => Ok(Some((row.try_get("ciphertext")?, row.try_get("nonce")?))),
                    None => Ok(None),
                }
            
    }).await;
    (tx, res)
})
}).await?;

        let mut from_cache = false;
        let proposals: Vec<Value> = if let Some((ct, nonce)) = cached_ct {
            if nonce.len() == 24 {
                let cipher = self.cache_cipher()?;
                if let Ok(plain) = cipher.decrypt(XNonce::from_slice(&nonce), ct.as_ref()) {
                    if let Ok(v) = serde_json::from_slice::<Vec<Value>>(&plain) {
                        from_cache = true;
                        v
                    } else {
                        self.llm.extract(&text).await?
                    }
                } else {
                    self.llm.extract(&text).await?
                }
            } else {
                self.llm.extract(&text).await?
            }
        } else {
            self.llm.extract(&text).await?
        };

        if !from_cache {
            let plain = serde_json::to_vec(&proposals).unwrap_or_default();
            let cipher = self.cache_cipher()?;
            let mut nb = [0u8; 24];
            rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut nb);
            let nonce = XNonce::from_slice(&nb);
            if let Ok(ct) = cipher.encrypt(nonce, plain.as_ref()) {
                let ck2 = cache_key.clone();
                let nonce_v = nonce.to_vec();
                let model_snap = self.llm.model_snapshot();
                let _ = self.store.run_space_tx(space_id, auth, |mut tx| {

                    
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                        sqlx::query("INSERT INTO inference_cache (tenant_id, cache_key, ciphertext, nonce, model_snapshot, expires_at) VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, clock_timestamp() + interval '30 days') ON CONFLICT DO NOTHING")
                            .bind(&ck2).bind(&ct).bind(&nonce_v).bind(&model_snap).execute(&mut *conn).await?;
                        Ok(())
                    
    }).await;
    (tx, res)
})
}).await;
            }
        }

        fn sanitize_llm_predicate_id(raw: &str) -> Option<String> {
            let t = raw.trim();
            let alias = match t {
                "居住地" | "现居城市" | "所在城市" | "居住城市" => Some("lives_in_city"),
                "住所" | "居住地址" => Some("lives_in"),
                "工作单位" | "就职公司" | "雇主" => Some("works_at"),
                "职位" | "岗位" | "头衔" => Some("job_title"),
                "编辑器" | "常用编辑器" | "偏好编辑器" => Some("preferred_editor"),
                "语言" | "编程语言" | "常用语言" => Some("uses_language"),
                "喜欢" | "偏好" | "爱好" => Some("likes"),
                "讨厌" | "不喜欢" => Some("dislikes"),
                "过敏" | "过敏源" | "过敏原" | "过敏食物" => Some("allergic_to"),
                "昵称" | "代号" => Some("nickname"),
                _ => None,
            };
            if let Some(a) = alias {
                return Some(a.to_string());
            }
            let mut out = String::with_capacity(raw.len().min(64));
            for c in t.to_lowercase().chars() {
                if c.is_ascii_lowercase() || c.is_ascii_digit() {
                    out.push(c);
                } else if !out.ends_with('_') {
                    out.push('_');
                }
            }
            let mut s = out.trim_matches('_').to_string();
            if s.is_empty() {
                return None;
            }
            if s.as_bytes().first().map(|b| b.is_ascii_digit()).unwrap_or(false) {
                s = format!("p_{s}");
            }
            if s.len() > 64 {
                s.truncate(64);
                while s.ends_with('_') {
                    s.pop();
                }
            }
            if s.len() < 2 || !s.as_bytes().first().map(|b| b.is_ascii_lowercase()).unwrap_or(false) {
                return None;
            }
            Some(s)
        }

        struct LlmCand {
            pred: String,
            scope: Value,
            obj_value: Value,
            label: String,
            quote: Option<String>,
            modality: String,
            polarity: String,
            conf: f64,
            valid_from: DateTime<Utc>,
            valid_to: Option<DateTime<Utc>>,
            embed_label: String,
            subject_text: Option<String>,
        }

        let mut cands: Vec<LlmCand> = Vec::new();
        for p in proposals.iter().take(64) {
            let Some(pred_id_c) = p.get("predicate_id").and_then(Value::as_str).and_then(sanitize_llm_predicate_id) else {
                continue;
            };
            let obj_text = p.get("object_text").and_then(Value::as_str).map(str::to_string);
            let obj_value = p.get("object_value").cloned().filter(|v| !v.is_null()).or_else(|| obj_text.clone().map(Value::String));
            let Some(obj_value) = obj_value else { continue };
            let label = obj_text.unwrap_or_else(|| obj_value.as_str().map(str::to_string).unwrap_or_else(|| obj_value.to_string()));
            if label.is_empty() || label.len() > 2000 {
                continue;
            }
            let scope = p.get("scope").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
            let modality = match p.get("modality").and_then(Value::as_str).unwrap_or("").to_lowercase().as_str() {
                "actual" => "actual".into(),
                "planned" => "planned".into(),
                "hypothetical" => "hypothetical".into(),
                "reported" => "reported".into(),
                _ => modality.clone(),
            };
            let polarity = match p.get("polarity").and_then(Value::as_str).unwrap_or("").to_lowercase().as_str() {
                "negative" => "negative".into(),
                "positive" => "positive".into(),
                _ => polarity.clone(),
            };
            let valid_from = p.get("valid_from").and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc)).unwrap_or(reference_time);
            let valid_to = p.get("valid_to").and_then(Value::as_str).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc)).filter(|t| *t > valid_from);
            let conf = p.get("confidence").and_then(Value::as_f64).unwrap_or(0.7).clamp(0.0, 1.0);
            let quote = p.get("quote").and_then(Value::as_str).filter(|q| !q.is_empty()).map(str::to_string);
            let embed_label = format!("{pred_id_c} {label}");
            let subject_text = p.get("subject_text").and_then(Value::as_str)
                .or_else(|| p.get("subject").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.chars().count() <= 120)
                .map(str::to_string);
            cands.push(LlmCand { pred: pred_id_c, scope, obj_value, label, quote, modality, polarity, conf, valid_from, valid_to, embed_label, subject_text });
        }

        if cands.is_empty() {
            if mark_jobs_done {
                self.store.run_space_tx(space_id, auth, |mut tx| {
                    Box::pin(async move {
                        let r = sqlx::query("UPDATE jobs SET status='succeeded', updated_at=clock_timestamp() WHERE space_id=$1 AND kind='extract_episode' AND input->>'episode_id' = $2 AND status='queued'")
                            .bind(space_id).bind(episode_id.to_string()).execute(&mut *tx).await.map(|_| ());
                        (tx, r.map_err(StoreError::from))
                    })
                }).await?;
            }
            return Ok(0);
        }

        let embed_texts: Vec<String> = cands.iter().map(|c| c.embed_label.clone()).collect();
        let vecs = self.embedder.embed(&embed_texts).await?;

        let mut count = 0usize;
        let mut skipped = 0usize;
        for (idx, cand) in cands.iter().enumerate() {
            let pred_id_c = cand.pred.clone();
            let scope = cand.scope.clone();
            let obj_value = cand.obj_value.clone();
            let label_str = cand.label.clone();
            let quote_ref = cand.quote.as_deref();
            let (ss, se, qh) = if let Some(q) = quote_ref {
                if let Some(pos) = text.find(q) {
                    (Some(pos as i64), Some((pos + q.len()) as i64), Some(sha_tag(q.as_bytes())))
                } else {
                    (None, None, None)
                }
            } else {
                (None, None, None)
            };
            let exp_name = cand.subject_text.clone().unwrap_or_else(|| experiencer_id.clone());
            let stmt = format!("{exp_name} {pred_id_c} {label_str}");
            let pv = vecs.get(idx).cloned();
            let conf = cand.conf;
            let valid_from = cand.valid_from;
            let valid_to = cand.valid_to;
            let time_precision = time_precision.clone();
            let modality = cand.modality.clone();
            let polarity = cand.polarity.clone();
            let trust_tier = trust_tier.clone();
            let source_kind = source_kind.clone();

            let made_res = self.store.run_space_tx(space_id, auth, |mut tx| {

                
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                    let bm = load_branch_meta(&mut *conn, space_id, branch_id).await?;
                    let subj_id = Engine::resolve_or_create_entity_by_name(self, &mut *conn, space_id, &exp_name, "subject").await?;
                    let spec = FactWriteSpec {
                        subject_entity_id: subj_id, predicate_id: pred_id_c, object_entity_id: None, object_value: Some(obj_value),
                        scope, valid_from, valid_to, time_precision: time_precision.clone(),
                        modality, polarity, confidence: conf,
                        trust_tier: trust_tier.clone(), source_kind: source_kind.clone(), epistemic_origin: "inferred".into(),
                        reference_time, assertion_id: None, assertion_statement: stmt,
                        expected_revision_id: None, explicit_user_correction: false, explicit_time_anchor: true,
                    };
                    write_fact_in_tx(self, &mut *conn, space_id, &bm, auth, &spec, Some((episode_id, ss, se, qh)), pv.as_deref(), None).await
                
    }).await;
    (tx, res)
})
}).await;
            match made_res {
                Ok(made) => {
                    if !made.deduplicated {
                        count += 1;
                    }
                }
                Err(e) => {
                    skipped += 1;
                    tracing::warn!(space_id = %space_id, episode_id = %episode_id, code = %e.code, msg = %e.message, "skipping failed LLM fact proposal");
                }
            }
        }

        if skipped > 0 {
            tracing::warn!(space_id = %space_id, episode_id = %episode_id, skipped, written = count, "episode extraction skipped invalid or failed proposals");
        }

        if mark_jobs_done {
            self.store.run_space_tx(space_id, auth, |mut tx| {
Box::pin(async move {
    let res = sqlx::query("UPDATE jobs SET status='succeeded', updated_at=clock_timestamp() WHERE space_id=$1 AND kind='extract_episode' AND input->>'episode_id' = $2 AND status='queued'")
        .bind(space_id).bind(episode_id.to_string()).execute(&mut *tx).await.map(|_| ());
    (tx, res.map_err(StoreError::from))
})
}).await?;
        }

        Ok(count)
    }
}
