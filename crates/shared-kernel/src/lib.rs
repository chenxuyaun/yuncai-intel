use chrono::{DateTime, Duration, Utc};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
use thiserror::Error;
use utoipa::ToSchema;
use uuid::Uuid;

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn default_tenant_id() -> Uuid {
    Uuid::from_u128(0x0000_0000_0000_7000_8000_0000_0000_0001)
}

#[derive(Debug, Error)]
pub enum KernelError {
    #[error("审批密钥加载失败：{0}")]
    KeyLoad(String),
    #[error("审批令牌签名无效")]
    InvalidSignature,
    #[error("审批令牌已过期")]
    TokenExpired,
    #[error("文章内容哈希不匹配（审批后内容被篡改）")]
    ArticleHashMismatch,
    #[error("不可篡改审计链校验失败")]
    AuditChainBroken,
    #[error("预算熔断：{0}")]
    BudgetExceeded(String),
}

/// Real 4-dimensional budget policy enforced before every LLM/tool step.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BudgetPolicy {
    pub max_turns: u32,
    pub max_tool_calls: u32,
    pub max_total_tokens: u64,
    pub max_cost_usd: f64,
}

impl Default for BudgetPolicy {
    fn default() -> Self {
        Self {
            max_turns: 16,
            max_tool_calls: 24,
            max_total_tokens: 250_000,
            max_cost_usd: 1.50,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct BudgetUsage {
    pub turns_used: u32,
    pub tool_calls_used: u32,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
}

impl BudgetUsage {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }

    pub fn enforce(&self, policy: &BudgetPolicy) -> Result<(), KernelError> {
        if self.turns_used >= policy.max_turns {
            return Err(KernelError::BudgetExceeded(format!(
                "轮次触顶（{}/{}）",
                self.turns_used, policy.max_turns
            )));
        }
        if self.tool_calls_used >= policy.max_tool_calls {
            return Err(KernelError::BudgetExceeded(format!(
                "工具调用触顶（{}/{}）",
                self.tool_calls_used, policy.max_tool_calls
            )));
        }
        if self.total_tokens() >= policy.max_total_tokens {
            return Err(KernelError::BudgetExceeded(format!(
                "Token 触顶（{}/{}）",
                self.total_tokens(),
                policy.max_total_tokens
            )));
        }
        if self.cost_usd >= policy.max_cost_usd {
            return Err(KernelError::BudgetExceeded(format!(
                "费用触顶（${:.4}/${:.4}）",
                self.cost_usd, policy.max_cost_usd
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HumanApprovalToken {
    pub approval_id: Uuid,
    pub run_id: Uuid,
    pub article_id: Uuid,
    pub article_sha256: String,
    pub approver_user_id: String,
    pub expires_at: DateTime<Utc>,
    pub signature_hex: String,
}

fn approval_message(
    approval_id: Uuid,
    run_id: Uuid,
    article_id: Uuid,
    article_sha256: &str,
    approver_user_id: &str,
    expires_at: DateTime<Utc>,
) -> Vec<u8> {
    format!(
        "{}|{}|{}|{}|{}|{}",
        approval_id,
        run_id,
        article_id,
        article_sha256,
        approver_user_id,
        expires_at.timestamp()
    )
    .into_bytes()
}

/// Persistent Ed25519 signing authority.
/// Loads from `APPROVAL_SIGNING_KEY_HEX` or persisted key file `APPROVAL_KEY_PATH` (creates once on first run).
/// Refuses to silently rotate corrupted keys.
pub struct ApprovalAuthority {
    signing_key: SigningKey,
}

impl ApprovalAuthority {
    pub fn from_env_or_file(default_path: &Path) -> Result<Self, KernelError> {
        if let Ok(hex_key) = std::env::var("APPROVAL_SIGNING_KEY_HEX") {
            let trimmed = hex_key.trim();
            if !trimmed.is_empty() {
                return Self::from_hex(trimmed);
            }
        }
        let path_str = std::env::var("APPROVAL_KEY_PATH").ok();
        let path = path_str
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(Path::new)
            .unwrap_or(default_path);
        if path.exists() {
            let content = std::fs::read_to_string(path)
                .map_err(|e| KernelError::KeyLoad(format!("读取密钥文件 {} 失败：{e}", path.display())))?;
            return Self::from_hex(content.trim());
        }
        let mut csprng = OsRng;
        let sk = SigningKey::generate(&mut csprng);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| KernelError::KeyLoad(format!("创建密钥目录失败：{e}")))?;
        }
        std::fs::write(path, hex::encode(sk.to_bytes()))
            .map_err(|e| KernelError::KeyLoad(format!("写入密钥文件失败：{e}")))?;
        Ok(Self { signing_key: sk })
    }

    pub fn from_hex(hex_str: &str) -> Result<Self, KernelError> {
        let raw = hex::decode(hex_str).map_err(|e| KernelError::KeyLoad(format!("密钥 hex 无效：{e}")))?;
        let arr: [u8; 32] = raw
            .try_into()
            .map_err(|_| KernelError::KeyLoad("Ed25519 私钥必须为 32 字节".into()))?;
        Ok(Self {
            signing_key: SigningKey::from_bytes(&arr),
        })
    }

    pub fn verifying_key(&self) -> VerifyingKey {
        self.signing_key.verifying_key()
    }

    pub fn sign_approval(
        &self,
        run_id: Uuid,
        article_id: Uuid,
        article_sha256: &str,
        approver_user_id: &str,
        ttl_minutes: i64,
    ) -> HumanApprovalToken {
        let approval_id = Uuid::now_v7();
        let expires_at = Utc::now() + Duration::minutes(ttl_minutes.max(1));
        let msg = approval_message(
            approval_id,
            run_id,
            article_id,
            article_sha256,
            approver_user_id,
            expires_at,
        );
        let sig = self.signing_key.sign(&msg);
        HumanApprovalToken {
            approval_id,
            run_id,
            article_id,
            article_sha256: article_sha256.to_string(),
            approver_user_id: approver_user_id.to_string(),
            expires_at,
            signature_hex: hex::encode(sig.to_bytes()),
        }
    }

    pub fn verify_token(
        &self,
        token: &HumanApprovalToken,
        current_article_sha256: &str,
    ) -> Result<(), KernelError> {
        if Utc::now() > token.expires_at {
            return Err(KernelError::TokenExpired);
        }
        if token.article_sha256 != current_article_sha256 {
            return Err(KernelError::ArticleHashMismatch);
        }
        let raw_sig = hex::decode(&token.signature_hex).map_err(|_| KernelError::InvalidSignature)?;
        let sig = Signature::from_slice(&raw_sig).map_err(|_| KernelError::InvalidSignature)?;
        let msg = approval_message(
            token.approval_id,
            token.run_id,
            token.article_id,
            &token.article_sha256,
            &token.approver_user_id,
            token.expires_at,
        );
        self.verifying_key()
            .verify(&msg, &sig)
            .map_err(|_| KernelError::InvalidSignature)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AuditLogEntry {
    pub seq_id: u64,
    pub tenant_id: Uuid,
    pub actor_id: String,
    pub action: String,
    pub resource_id: Uuid,
    pub payload_json: serde_json::Value,
    pub prev_entry_hash: String,
    pub entry_hash: String,
    pub created_at: DateTime<Utc>,
}

impl AuditLogEntry {
    pub fn seal(
        seq_id: u64,
        tenant_id: Uuid,
        actor_id: impl Into<String>,
        action: impl Into<String>,
        resource_id: Uuid,
        payload_json: serde_json::Value,
        prev_entry_hash: impl Into<String>,
    ) -> Self {
        let actor_id = actor_id.into();
        let action = action.into();
        let prev_entry_hash = prev_entry_hash.into();
        let created_at = Utc::now();
        let canonical = format!(
            "{}|{}|{}|{}|{}|{}|{}",
            prev_entry_hash,
            tenant_id,
            actor_id,
            action,
            resource_id,
            serde_json::to_string(&payload_json).unwrap_or_default(),
            created_at.timestamp_millis()
        );
        let entry_hash = sha256_hex(canonical.as_bytes());
        Self {
            seq_id,
            tenant_id,
            actor_id,
            action,
            resource_id,
            payload_json,
            prev_entry_hash,
            entry_hash,
            created_at,
        }
    }

    pub fn verify_link(&self, expected_prev_hash: &str) -> Result<(), KernelError> {
        if self.prev_entry_hash != expected_prev_hash {
            return Err(KernelError::AuditChainBroken);
        }
        let canonical = format!(
            "{}|{}|{}|{}|{}|{}|{}",
            self.prev_entry_hash,
            self.tenant_id,
            self.actor_id,
            self.action,
            self.resource_id,
            serde_json::to_string(&self.payload_json).unwrap_or_default(),
            self.created_at.timestamp_millis()
        );
        if sha256_hex(canonical.as_bytes()) != self.entry_hash {
            return Err(KernelError::AuditChainBroken);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_guard_enforces_all_four_dimensions() {
        let policy = BudgetPolicy {
            max_turns: 2,
            max_tool_calls: 3,
            max_total_tokens: 100,
            max_cost_usd: 0.5,
        };
        assert!(BudgetUsage::default().enforce(&policy).is_ok());
        assert!(BudgetUsage { turns_used: 2, ..Default::default() }.enforce(&policy).is_err());
        assert!(BudgetUsage { tool_calls_used: 3, ..Default::default() }.enforce(&policy).is_err());
        assert!(BudgetUsage { input_tokens: 60, output_tokens: 40, ..Default::default() }.enforce(&policy).is_err());
        assert!(BudgetUsage { cost_usd: 0.5, ..Default::default() }.enforce(&policy).is_err());
    }

    #[test]
    fn approval_key_persists_across_reloads() {
        let dir = std::env::temp_dir().join(format!("yuncai_key_{}", Uuid::now_v7()));
        let key_path = dir.join("ed25519.key");
        let a1 = ApprovalAuthority::from_env_or_file(&key_path).unwrap();
        let a2 = ApprovalAuthority::from_env_or_file(&key_path).unwrap();
        assert_eq!(a1.verifying_key().to_bytes(), a2.verifying_key().to_bytes());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn approval_token_detects_tampering() {
        let dir = std::env::temp_dir().join(format!("yuncai_tok_{}", Uuid::now_v7()));
        let auth = ApprovalAuthority::from_env_or_file(&dir.join("k.key")).unwrap();
        let hash = sha256_hex(b"good");
        let tok = auth.sign_approval(Uuid::now_v7(), Uuid::now_v7(), &hash, "editor", 5);
        assert!(auth.verify_token(&tok, &hash).is_ok());
        assert!(matches!(auth.verify_token(&tok, &sha256_hex(b"bad")), Err(KernelError::ArticleHashMismatch)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
