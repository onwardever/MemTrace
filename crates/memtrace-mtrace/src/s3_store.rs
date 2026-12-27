use std::sync::Arc;

use bytes::Bytes;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use sqlx::Row;
use uuid::Uuid;

use memtrace_core::hash::sha256_hex;
use memtrace_core::s3::S3Config;
use memtrace_store::pool::Store;

use crate::MResult;
use memtrace_store::StoreError;

type HmacSha256 = Hmac<Sha256>;

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut m = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts arbitrary key length");
    m.update(data);
    m.finalize().into_bytes().to_vec()
}

fn valid_key_segment(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
}

#[derive(Clone)]
pub struct S3Client {
    cfg: S3Config,
    http: reqwest::Client,
}

impl S3Client {
    pub fn new(cfg: S3Config) -> Self {
        Self {
            cfg,
            http: reqwest::Client::builder().timeout(std::time::Duration::from_secs(120)).build().unwrap_or_default(),
        }
    }

    fn bucket_base_url(&self) -> MResult<reqwest::Url> {
        let base = format!("{}/{}", self.cfg.endpoint.trim_end_matches('/'), self.cfg.bucket.trim());
        reqwest::Url::parse(&base).map_err(|e| StoreError::internal(format!("invalid s3 endpoint/bucket URL: {e}")))
    }

    fn object_url(&self, object_key: &str) -> MResult<reqwest::Url> {
        if !valid_key_segment(object_key) {
            return Err(StoreError::internal(format!("unsafe S3 object key '{object_key}'")));
        }
        let base = self.bucket_base_url()?;
        reqwest::Url::parse(&format!("{}/{}", base.as_str(), object_key))
            .map_err(|e| StoreError::internal(format!("invalid s3 object URL: {e}")))
    }

    fn namespaced_key(&self, kind: &str, tenant_id: Uuid, key: &str) -> String {
        let prefix = self.cfg.prefix.trim().trim_matches('/');
        let safe_key = key.strip_suffix(".mtrace").unwrap_or(key);
        let p = if prefix.is_empty() { String::new() } else { format!("{prefix}/") };
        format!("{p}{kind}/{tenant_id}/{safe_key}")
    }

    async fn signed_request(&self, method: &str, url: reqwest::Url, body: Vec<u8>, content_type: Option<&str>) -> MResult<reqwest::Response> {
        let now = chrono::Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let payload_hash = sha256_hex(&body);

        let host_header = match url.port() {
            Some(p) => format!("{}:{p}", url.host_str().unwrap_or("localhost")),
            None => url.host_str().unwrap_or("localhost").to_string(),
        };

        let canonical_uri = url.path();
        let canonical_headers = format!("host:{host_header}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n");
        let signed_headers = "host;x-amz-content-sha256;x-amz-date";
        let canonical_request = format!(
            "{method}\n{canonical_uri}\n\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
        );
        let scope = format!("{date_stamp}/{}/s3/aws4_request", self.cfg.region);
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            sha256_hex(canonical_request.as_bytes())
        );

        let k_date = hmac_sha256(format!("AWS4{}", self.cfg.secret_key).as_bytes(), date_stamp.as_bytes());
        let k_region = hmac_sha256(&k_date, self.cfg.region.as_bytes());
        let k_service = hmac_sha256(&k_region, b"s3");
        let k_signing = hmac_sha256(&k_service, b"aws4_request");
        let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));
        let auth_header = format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}", self.cfg.access_key);

        let mut rb = self.http.request(method.parse().map_err(|_| StoreError::internal("bad http method"))?, url)
            .header("host", &host_header)
            .header("x-amz-content-sha256", &payload_hash)
            .header("x-amz-date", &amz_date)
            .header("Authorization", auth_header);
        if let Some(ct) = content_type {
            rb = rb.header("content-type", ct);
        }
        rb = rb.body(Bytes::from(body));
        rb.send().await.map_err(|e| StoreError::business("MTX-S3-NETWORK", format!("S3 request transport failed: {e}")))
    }

    pub async fn put_object(&self, kind: &str, tenant_id: Uuid, key: &str, bytes: &[u8]) -> MResult<()> {
        let url = self.object_url(&self.namespaced_key(kind, tenant_id, key))?;
        let ct = if kind == "plan" || kind == "export" { "application/x-tar" } else { "application/octet-stream" };
        let resp = self.signed_request("PUT", url, bytes.to_vec(), Some(ct)).await?;
        let status = resp.status();
        if !status.is_success() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(StoreError::business("MTX-S3-PUT", format!("S3 PUT failed HTTP {status}: {}", txt.chars().take(300).collect::<String>())));
        }
        Ok(())
    }

    pub async fn get_object(&self, kind: &str, tenant_id: Uuid, key: &str) -> MResult<Option<Vec<u8>>> {
        let url = self.object_url(&self.namespaced_key(kind, tenant_id, key))?;
        let resp = self.signed_request("GET", url, Vec::new(), None).await?;
        let status = resp.status();
        if status.as_u16() == 404 {
            return Ok(None);
        }
        if !status.is_success() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(StoreError::business("MTX-S3-GET", format!("S3 GET failed HTTP {status}: {}", txt.chars().take(300).collect::<String>())));
        }
        let b = resp.bytes().await.map_err(|e| StoreError::business("MTX-S3-GET", format!("S3 read body failed: {e}")))?;
        Ok(Some(b.to_vec()))
    }

    pub async fn create_bucket(&self) -> MResult<()> {
        let url = self.bucket_base_url()?;
        let resp = self.signed_request("PUT", url, Vec::new(), None).await?;
        let status = resp.status();
        if status.is_success() || status.as_u16() == 409 {
            return Ok(());
        }
        let txt = resp.text().await.unwrap_or_default();
        Err(StoreError::business("MTX-S3-CREATE-BUCKET", format!("S3 create bucket failed HTTP {status}: {}", txt.chars().take(300).collect::<String>())))
    }
}

fn build_s3_client(s3_cfg: &Option<S3Config>) -> Option<S3Client> {
    s3_cfg.as_ref().filter(|c| c.is_complete()).map(|c| S3Client::new(c.clone()))
}

pub async fn put_transfer_object(
    store: Arc<Store>,
    s3_cfg: Option<S3Config>,
    kind: String,
    tenant_id: Uuid,
    key: String,
    bytes: Bytes,
    expires_in_secs: Option<i64>,
) -> MResult<()> {
    if let Some(s3) = build_s3_client(&s3_cfg) {
        s3.put_object(&kind, tenant_id, &key, &bytes).await?;
        return Ok(());
    }

    let pool = store.admin_pool.clone();
    let data_vec = bytes.to_vec();
    let byte_len = data_vec.len() as i64;
    let sha_hex = sha256_hex(&data_vec);
    let mut tx = pool.begin().await?;
    if kind == "blob" {
        sqlx::query(
            "INSERT INTO public.transfer_blobs (tenant_id, kind, object_key, data, byte_len, sha256, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, NULL) ON CONFLICT (tenant_id, kind, object_key) DO NOTHING",
        )
        .bind(tenant_id).bind(&kind).bind(&key).bind(&data_vec).bind(byte_len).bind(&sha_hex)
        .execute(&mut *tx).await?;
    } else {
        let exp_expr = expires_in_secs.map(|s| format!("clock_timestamp() + ({s}::bigint * interval '1 second')"))
            .unwrap_or_else(|| "NULL".to_string());
        let sql = format!(
            "INSERT INTO public.transfer_blobs (tenant_id, kind, object_key, data, byte_len, sha256, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, {exp_expr}) \
             ON CONFLICT (tenant_id, kind, object_key) DO UPDATE SET data=EXCLUDED.data, byte_len=EXCLUDED.byte_len, sha256=EXCLUDED.sha256, expires_at=EXCLUDED.expires_at, updated_at=clock_timestamp()"
        );
        sqlx::query(&sql)
            .bind(tenant_id).bind(&kind).bind(&key).bind(&data_vec).bind(byte_len).bind(&sha_hex)
            .execute(&mut *tx).await?;
    }
    // Opportunistic bounded cleanup of expired plan objects.
    sqlx::query("DELETE FROM public.transfer_blobs WHERE kind='plan' AND expires_at IS NOT NULL AND expires_at < clock_timestamp()")
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn get_transfer_object(
    store: Arc<Store>,
    s3_cfg: Option<S3Config>,
    kind: String,
    tenant_id: Uuid,
    key: String,
) -> MResult<Option<Vec<u8>>> {
    if let Some(s3) = build_s3_client(&s3_cfg) {
        let found = s3.get_object(&kind, tenant_id, &key).await?;
        if found.is_some() {
            return Ok(found);
        }
        // Fall through to PG in case a mixed-mode deployment wrote PG objects before S3 config.
    }

    let pool = store.admin_pool.clone();
    let mut tx = pool.begin().await?;
    let r = sqlx::query(
        "SELECT data FROM public.transfer_blobs WHERE tenant_id=$1 AND kind=$2 AND object_key=$3 \
         AND (expires_at IS NULL OR expires_at > clock_timestamp()) LIMIT 1",
    )
    .bind(tenant_id).bind(&kind).bind(&key)
    .fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    Ok(r.map(|row| row.get::<Vec<u8>, _>("data")))
}

pub async fn delete_expired_transfer_objects(store: Arc<Store>) -> u64 {
    let pool = store.admin_pool.clone();
    let res: Result<u64, StoreError> = async {
        let mut tx = pool.begin().await?;
        let r = sqlx::query("DELETE FROM public.transfer_blobs WHERE expires_at IS NOT NULL AND expires_at < clock_timestamp()")
            .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(r.rows_affected())
    }
    .await;
    res.unwrap_or_default()
}
