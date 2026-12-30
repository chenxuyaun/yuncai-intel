use async_trait::async_trait;
use ports::{PortError, SnapshotStorePort};
use std::io::{Cursor, Read};
use uuid::Uuid;

/// Real SeaweedFS S3 Bronze snapshot store (replaces EOL MinIO CE).
/// Compresses immutable snapshots with Zstd and fails loudly on any non-2xx response.
#[derive(Clone)]
pub struct SeaweedFsStore {
    s3_endpoint: String,
    bucket: String,
    http: reqwest::Client,
}

impl SeaweedFsStore {
    pub fn new(s3_endpoint: impl Into<String>, bucket: impl Into<String>) -> Self {
        Self {
            s3_endpoint: s3_endpoint.into().trim_end_matches('/').to_string(),
            bucket: bucket.into(),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .expect("seaweedfs http client"),
        }
    }

    pub fn from_env() -> Result<Self, PortError> {
        let ep = std::env::var("SEAWEEDFS_S3_URL")
            .map_err(|_| PortError::MissingConfig("必须配置 SEAWEEDFS_S3_URL（例如 http://127.0.0.1:8333）".into()))?;
        let bucket = std::env::var("SEAWEEDFS_BUCKET").unwrap_or_else(|_| "intel-bronze".into());
        Ok(Self::new(ep, bucket))
    }

    /// Bounded Zstd decompression preventing zip-bomb memory exhaustion during inspection previews.
    /// Returns `(decompressed_bytes, truncated)`.
    pub async fn get_zstd_bounded(&self, uri: &str, max_bytes: usize) -> Result<(Vec<u8>, bool), PortError> {
        let key = uri
            .strip_prefix(&format!("s3://{}/", self.bucket))
            .ok_or_else(|| PortError::Storage(format!("无效快照 URI：{uri}")))?;
        let url = format!("{}/{}/{key}", self.s3_endpoint, self.bucket);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| PortError::Storage(format!("SeaweedFS GET 快照失败：{e}")))?;
        if !resp.status().is_success() {
            return Err(PortError::Storage(format!(
                "SeaweedFS GET 快照返回 HTTP {}",
                resp.status()
            )));
        }
        let compressed = resp
            .bytes()
            .await
            .map_err(|e| PortError::Storage(format!("读取 SeaweedFS 响应失败：{e}")))?;
        let decoder = zstd::stream::read::Decoder::new(Cursor::new(&compressed[..]))
            .map_err(|e| PortError::Storage(format!("Zstd 解码器初始化失败：{e}")))?;
        let mut buf = Vec::with_capacity(max_bytes.min(64 * 1024));
        decoder
            .take((max_bytes + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|e| PortError::Storage(format!("Zstd 受限解压失败：{e}")))?;
        let truncated = buf.len() > max_bytes;
        if truncated {
            buf.truncate(max_bytes);
        }
        Ok((buf, truncated))
    }

    /// Stores raw image bytes (e.g. bespoke generated cover PNG) in SeaweedFS.
    pub async fn put_raw_object(&self, key: &str, content_type: &str, bytes: &[u8]) -> Result<String, PortError> {
        let url = format!("{}/{}/{key}", self.s3_endpoint, self.bucket);
        let resp = self
            .http
            .put(&url)
            .header("Content-Type", content_type)
            .body(bytes.to_vec())
            .send()
            .await
            .map_err(|e| PortError::Storage(format!("SeaweedFS PUT 对象失败：{e}")))?;
        if !resp.status().is_success() {
            return Err(PortError::Storage(format!(
                "SeaweedFS PUT 对象返回 HTTP {}",
                resp.status()
            )));
        }
        Ok(format!("s3://{}/{key}", self.bucket))
    }

    pub async fn get_raw_object(&self, key: &str) -> Result<Vec<u8>, PortError> {
        let url = format!("{}/{}/{key}", self.s3_endpoint, self.bucket);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| PortError::Storage(format!("SeaweedFS GET 对象失败：{e}")))?;
        if !resp.status().is_success() {
            return Err(PortError::Storage(format!(
                "SeaweedFS GET 对象返回 HTTP {}",
                resp.status()
            )));
        }
        resp.bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|e| PortError::Storage(format!("读取 SeaweedFS 对象失败：{e}")))
    }

    pub async fn ensure_bucket(&self) -> Result<(), PortError> {
        let url = format!("{}/{}", self.s3_endpoint, self.bucket);
        let head = self
            .http
            .head(&url)
            .send()
            .await
            .map_err(|e| PortError::Storage(format!("SeaweedFS HEAD 桶失败：{e}")))?;
        if head.status().is_success() {
            return Ok(());
        }
        let put = self
            .http
            .put(&url)
            .send()
            .await
            .map_err(|e| PortError::Storage(format!("SeaweedFS 创建桶失败：{e}")))?;
        if !put.status().is_success() && put.status().as_u16() != 409 {
            return Err(PortError::Storage(format!(
                "SeaweedFS 创建桶返回 HTTP {}",
                put.status()
            )));
        }
        Ok(())
    }
}

#[async_trait]
impl SnapshotStorePort for SeaweedFsStore {
    async fn put_zstd(&self, tenant_id: Uuid, sha256: &str, raw_bytes: &[u8]) -> Result<String, PortError> {
        let compressed = zstd::encode_all(Cursor::new(raw_bytes), 3)
            .map_err(|e| PortError::Storage(format!("Zstd 压缩失败：{e}")))?;
        let key = format!("{tenant_id}/{sha256}.zst");
        let url = format!("{}/{}/{key}", self.s3_endpoint, self.bucket);
        let resp = self
            .http
            .put(&url)
            .header("Content-Type", "application/zstd")
            .body(compressed)
            .send()
            .await
            .map_err(|e| PortError::Storage(format!("SeaweedFS PUT 快照失败：{e}")))?;
        if !resp.status().is_success() {
            return Err(PortError::Storage(format!(
                "SeaweedFS PUT 快照返回 HTTP {}",
                resp.status()
            )));
        }
        Ok(format!("s3://{}/{key}", self.bucket))
    }

    async fn get_zstd(&self, uri: &str) -> Result<Vec<u8>, PortError> {
        let key = uri
            .strip_prefix(&format!("s3://{}/", self.bucket))
            .ok_or_else(|| PortError::Storage(format!("无效快照 URI：{uri}")))?;
        let url = format!("{}/{}/{key}", self.s3_endpoint, self.bucket);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| PortError::Storage(format!("SeaweedFS GET 快照失败：{e}")))?;
        if !resp.status().is_success() {
            return Err(PortError::Storage(format!(
                "SeaweedFS GET 快照返回 HTTP {}",
                resp.status()
            )));
        }
        let compressed = resp
            .bytes()
            .await
            .map_err(|e| PortError::Storage(format!("读取 SeaweedFS 响应失败：{e}")))?;
        zstd::decode_all(Cursor::new(&compressed[..]))
            .map_err(|e| PortError::Storage(format!("Zstd 解压失败：{e}")))
    }
}
