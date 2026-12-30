# ADR-001：模型中心与跨服务热路由架构

- **状态**：Implemented（P0+P1+P2 核心能力已落地并实测；可选 `0002_model_center.sql` 迁 PG18 留待多机容器部署）
- **范围**：`apps/yuncai-intel`（17 crates / 4 microservices，不改动父仓 `yuncai`）
- **前置基线**：`181740f`（已完成 `SettingsDrawer`、`settings.rs` 目录管理与服务端 `/models` 探测）

## 1. 背景与现状问题

`181740f` 已跑通模型中心的 **UI + `intel-gateway` 管理面**，但源码核对后存在 4 个跨服务架构缺口：

| 服务 / 模块 | 当前状态 | 问题 |
| :--- | :--- | :--- |
| `intel-ingestor` | 启动时 `DeepSeekClient::from_env()` | 仅调用 `SearchPort` / `FetchPort`（不调用 `LlmPort`）；换 Key 必须重启 |
| `intel-decomposer` | 启动时 `DeepSeekClient::from_env()`（`main.rs:156`，`prefer_pro: false`） | 不读 `.secrets/providers.json`，不热重载，不支持非 DeepSeek 模型 |
| `intel-orchestrator` | 启动时 `DeepSeekClient::from_env()`（`main.rs:563`，`prefer_pro: true`） | 不读 `.secrets/providers.json`，不热重载，无 Fallback 与单价联动 |
| `intel-gateway` | `settings.rs` 用 `std::env::set_var` + `RwLock<Option<...>>` | 仅热更新 `gateway` 自身；`DELETE` 后未清空内存 `st.muse`/`st.deepseek`；`Muse2API` 生图直写 `main.rs` 缺少端口抽象 |

同时，`crates/ports/src/lib.rs` 中已有 `LlmPort`（仅通过 `prefer_pro: bool` 区分模型），但缺少 `ImageGenPort`、能力角色枚举、多协议适配器与统一的 `ModelRegistry`。

## 2. 设计目标与非目标

### 目标
1. **能力角色路由（Role Routing）**：用明确的 `ModelRole` 替换 `prefer_pro: bool`，支持为不同任务绑定不同供应商与模型。
2. **目录与密钥物理分离**：元数据（供应商、模型清单、角色绑定、单价、主备顺序）与 API Key 严格隔离，Key 永不进入 NATS、数据库日志或前端响应。
3. **跨服务免重启热更新**：`intel-gateway` 保存或删除供应商后，下游 3 个服务无需重启即可切换到新模型配置与密钥。
4. **可观测与预算一致**：每次模型调用返回真实 `provider_id / model_id / latency_ms / cost_usd`，直接对接四维硬预算与活体架构运行图。

### 非目标（避免过度设计）
- 不新建独立的重型 LLM Proxy 微服务进程（4 个 Rust 服务直接引用内嵌 crate `infra-model-router`）。
- 不新增持久化的 JetStream Stream 存放配置事件（配置权威源是文件/DB，NATS 仅做低延迟通知）。
- 不触碰 `domain-core` 零 I/O 红线；模型路由抽象放在 `crates/ports`。
- 不改动微信 `draft-only` 红线与 X `manual-clipboard` 红线。

## 3. 总体架构

```mermaid
flowchart LR
    UI["SettingsDrawer<br/>模型中心 UI"] --> GW["intel-gateway<br/>管理面 + 脱敏"]
    GW -->|"写入目录 + 递增 config_version"| CAT[".secrets/providers.json<br/>（P2 可选迁 PG18）"]
    GW -->|"写入密钥（仅写不回显）"| ENV[".env / 本地密钥源"]
    GW -->|"发布轻量通知（不含明文 Key）"| NATS["NATS Core<br/>intel.config.models.updated.v1"]

    subgraph Router["新增 crate：crates/infra-model-router"]
        REG["Arc&lt;RwLock&lt;ModelRegistry&gt;&gt;<br/>角色绑定 · 单价表 · 熔断冷却"]
        OAI["OpenAI-Compatible<br/>（含 DeepSeek / Qwen / Ollama / Muse2API）"]
        ANT["Anthropic Messages<br/>（P2 扩展）"]
        REG --> OAI
        REG --> ANT
    end

    CAT -.->|"启动 / 收到事件 / 定期校验"| REG
    ENV -.->|"按 env_key 本地读取"| REG
    NATS -.->|"触发 reload"| REG

    REG --> GW2["intel-gateway<br/>role: Assist / Image"]
    REG --> DEC["intel-decomposer<br/>role: Extract"]
    REG --> ORC["intel-orchestrator<br/>role: Draft / Verify"]
    REG --> ING["intel-ingestor<br/>SearchPort / FetchPort"]
```

## 4. `crates/ports` 契约增量

保持现有 `SearchPort` / `FetchPort` / `SnapshotStorePort` / `PublisherPort` / `KnowledgeStorePort` 不变，仅做向后兼容扩展：

```rust
/// 模型调用能力角色，取代 `LlmRequest.prefer_pro: bool`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelRole {
    /// 结构化解构（intel-decomposer: 高吞吐低成本）
    Extract,
    /// 流式主笔成稿（intel-orchestrator: 长上下文与前缀缓存）
    Draft,
    /// 矛盾判定 / 逐句引用核验（可指向推理模型）
    Verify,
    /// 网关辅助问答 / 派生改写（intel-gateway）
    Assist,
    /// 封面与配图生成（ImageGenPort）
    Image,
}

#[derive(Debug, Clone)]
pub struct LlmRequest {
    pub role: ModelRole, // 新增；保留 prefer_pro 过渡期兼容，优先读 role
    pub static_system_prefix: String,
    pub user_prompt: String,
    pub temperature: f32,
    pub json_mode: bool,
    pub prefer_pro: bool,
}

#[derive(Debug, Clone)]
pub struct LlmResponse {
    pub content: String,
    pub provider_id: String, // 新增：如 "prov-deepseek"
    pub model: String,       // 真实返回或命中的 model_id
    pub latency_ms: u64,     // 新增
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,       // 由模型级单价表计算
    pub used_fallback: bool, // 新增：是否触发主备切换
}

#[derive(Debug, Clone)]
pub struct ImageGenRequest {
    pub prompt: String,
    pub size: String,        // 如 "1024x576" / "900x383"
    pub style_hint: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ImageGenResult {
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub provider_id: String,
    pub model: String,
    pub latency_ms: u64,
    pub estimated_cost_usd: f64,
}

#[async_trait]
pub trait ImageGenPort: Send + Sync {
    async fn generate(&self, req: ImageGenRequest) -> Result<ImageGenResult, PortError>;
}
```

## 5. 目录数据结构（`.secrets/providers.json` v2）

向上兼容现有 `181740f` 生成的数组结构（加载时若为旧数组自动升级为 `v2` 并补默认 `role_bindings`）：

```json
{
  "schema_version": 2,
  "config_version": 3,
  "updated_at": "2026-12-30T05:45:00Z",
  "role_bindings": {
    "extract": [
      { "provider_id": "prov-deepseek", "model_id": "deepseek-chat" }
    ],
    "draft": [
      { "provider_id": "prov-deepseek", "model_id": "deepseek-chat" }
    ],
    "verify": [
      { "provider_id": "prov-deepseek", "model_id": "deepseek-reasoner" },
      { "provider_id": "prov-deepseek", "model_id": "deepseek-chat" }
    ],
    "assist": [
      { "provider_id": "prov-deepseek", "model_id": "deepseek-chat" }
    ],
    "image": [
      { "provider_id": "prov-muse2api", "model_id": "muse-image" }
    ]
  },
  "providers": [
    {
      "id": "prov-deepseek",
      "provider_key": "deepseek",
      "display_name": "DeepSeek 官方",
      "protocol": "openai-compatible",
      "base_url": "https://api.deepseek.com",
      "env_key": "DEEPSEEK_API_KEY",
      "qps_limit": 4.5,
      "timeout_secs": 120,
      "enabled": true,
      "models": [
        {
          "id": "deepseek-chat",
          "name": "DeepSeek-V3",
          "purpose": "chat",
          "enabled": true,
          "input_usd_per_1m": 0.27,
          "cached_input_usd_per_1m": 0.07,
          "output_usd_per_1m": 1.10
        }
      ]
    }
  ]
}
```

### 关键约束
- **`providers.json` 绝不存明文 API Key**，仅存 `env_key` 引用名（例如 `DEEPSEEK_API_KEY`、`MUSE2API_API_KEY`、`PROVIDER_KEY_PROV_XXX`）。
- **`role_bindings.<role>` 是有序候选链**：索引 `0` 为主模型，后续项为自动 Fallback 备选。
- **原子写入**：先写 `providers.json.tmp`，`fsync` 后 `rename` 覆盖，避免并发热读到半截 JSON。

### 为什么 P0/P1 暂存 `.secrets/providers.json` 而非 PG18？
- 当前 4 个服务同机共享工作区，`.secrets/` 已在 `.gitignore` 中，零数据库迁移风险且可直接兼容 `181740f`。
- 等需要**多机容器部署**时，再在 P2 增加 `migrations/postgres/0002_model_center.sql` 迁入目录元数据（密钥仍走外部 Secret / 环境变量，不落 PG18）。

## 6. NATS 热重载契约

- **Subject**：`intel.config.models.updated.v1`（**NATS Core Pub/Sub**，不进持久化 JetStream）
- **Payload**（严禁携带任何密钥或 `env` 值）：
```json
{
  "event": "models_config_updated",
  "config_version": 3,
  "updated_at": "2026-12-30T05:45:00Z",
  "changed_provider_id": "prov-muse2api",
  "action": "upsert"
}
```
`action` 取值：`"upsert" | "delete" | "role_bindings"`.

### 同步与容错语义
1. **启动**：各服务直接从磁盘读取最新 `providers.json` 与 `.env`，不依赖历史消息。
2. **变更**：`intel-gateway` 完成原子写入后发布 `intel.config.models.updated.v1`（`delete` 同步清空本地内存槽位，修复 `181740f` 的残留问题）。
3. **消费**：各服务订阅该 subject，收到后比较 `incoming.config_version > current.config_version` 才执行 `reload()`，构造新 `ModelRegistry` 后整体替换 `Arc<RwLock<ModelRegistry>>` 内的快照（**失败保留旧快照**，只打 `WARN` 日志，绝不 crash 进程）。
4. **断线兜底**：每 30s 轻量检查一次 `providers.json` 的 `mtime` / `config_version`，即使 NATS 短暂断连或错过消息也能自动收敛。
5. **移除 `std::env::set_var`**：`reload()` 直接重新解析 `.env` 文件 + 读取启动时进程 env 快照，彻底消除多线程异步运行时改全局 env 的 `unsafe` 风险。

## 7. `crates/infra-model-router` 模块与回退策略

新增独立 crate，依赖：`domain-core`、`ports`、`infra-deepseek`、`reqwest`、`tokio`、`serde`、`serde_json`、`async-trait`、`tracing`。

| 子模块 | 职责 |
| :--- | :--- |
| `catalog.rs` | `ModelCatalogV2` 解析、旧数组迁移、原子写入、`.env` 安全读取（不改全局 env） |
| `registry.rs` | `ModelRegistry`（`Arc<RwLock<...>>`）、角色解析、供应商 `QpsLimiter`、客户端池、原子热替换 |
| `openai_compat.rs` | 通用 OpenAI 兼容适配器（`/chat/completions` + SSE 流式 + `/images/generations`），覆盖 DeepSeek、Qwen、OpenAI、Ollama、Muse2API |
| `anthropic.rs` | P2：Anthropic `/v1/messages` 协议适配器（含流式） |
| `pricing.rs` | 按 `input/cached_input/output_usd_per_1m` 计算 `cost_usd`；未配置单价时如实返回 `0.0` 并打标 `pricing_unknown`（不编造价格） |
| `router.rs` | 实现 `LlmPort` 与 `ImageGenPort`：按 `role_bindings[role]` 顺序执行 + 熔断冷却 + Fallback |

### 重试、熔断与 Fallback 规则
- **可触发重试 / 切备**：HTTP `429`、`500/502/503/504`、连接超时、DNS 错误。
- **立即返回错误（不盲目重试）**：`400` 参数错、`401/403` 鉴权错（避免浪费额度），但若该 `provider_id` 在候选链中有其他供应商，仍可切下一个。
- **流式保护**：`complete_stream` 仅在**首 token 发出前**失败才自动切备；一旦已向调用方推送 delta，不再无缝拼接另一个模型输出，直接返回错误以保证稿件一致性。
- **轻量熔断器**（按 `provider_id`）：连续失败 `3` 次进入 `30s` 冷却期（Half-Open 放行 1 次探测），冷却期内优先跳过到备选模型。

## 8. 安全与红线检查

- API 响应永不返回明文 Key，仅返回脱敏 `key_hint`。
- NATS 通知仅含 `config_version / changed_provider_id / action`，永不传 Key。
- `intel-gateway` 的 `GET /api/v1/settings` 与 `PUT /api/v1/settings/providers` 在热写失败时回滚目录变更并保留运行中旧 `ModelRegistry`。
- `providers.json` 仅存 `env_key` 名称，不存值；`.secrets/` 与 `.env` 保持在 `.gitignore` 中。
- `domain-core` 零 I/O 规则与 `architecture_fitness.rs` 不变；`infra-model-router` 不可被 `domain-core` 反向依赖。
- 探测 / 请求自定义 `base_url` 时（除本地 `127.0.0.1` / `localhost` 显式允许的 Ollama/ComfyUI 外），遵循 `infra-ssrf` 校验策略（可后续按白名单配置开关）。

## 9. 分期落地与验收标准

| 阶段 | 交付内容 | 验收标准（无界面可验证） |
| :--- | :--- | :--- |
| **P0：端口与路由器闭环** | 扩展 `ports`（`ModelRole`、`ImageGenPort`）；新建 `infra-model-router`（OpenAI 兼容 + `pricing` + `catalog v2`）；4 个服务切到 `ModelRouter`；修复 `DELETE` 清空 `st.muse`/`st.deepseek`；移除 `settings.rs` 中的 `std::env::set_var` | `cargo clippy -p domain-core -- -D warnings` 0 警告；`cargo test --workspace` 全绿；`DELETE` 默认生图后 `GET /api/v1/runs/{id}/cover` 立即返回 `503` |
| **P1：跨服务热更新** | `intel-gateway` 原子写 `providers.json` 后发布 `intel.config.models.updated.v1`；`ingestor`/`decomposer`/`orchestrator` 订阅 + 30s `mtime` 兜底热重载 | 不重启任何微服务的情况下，修改 `role_bindings.extract` 并触发一次运行，日志与响应显示命中新模型 |
| **P2：治理与可观测** | `anthropic.rs` 协议；熔断 + Fallback 单测；`role_bindings` 编辑 UI（按角色下拉选择主/备模型）；运行图节点展示本次 `provider/model/latency/cost`；可选 `0002_model_center.sql` 迁 PG18 | 主模型模拟 `503`/`429` 时自动切到备选并置 `used_fallback: true`；预算扣减使用真实模型单价 |

## 10. 待确认决策项

1. **目录权威源**：P0/P1 继续使用 `.secrets/providers.json`（零迁移、同机共享），多机部署再迁 PG18 `0002_model_center.sql`——是否认可？
2. **默认角色绑定**：是否按 `extract=deepseek-chat`、`draft=deepseek-chat`、`verify=deepseek-reasoner → deepseek-chat`、`assist=deepseek-chat`、`image=muse-image` 初始化？
3. **SSRF 策略**：本地 Ollama / ComfyUI 是否允许 `127.0.0.1` / `localhost` 私有地址放行，仅对公网域名启用常规校验？
4. **单价缺失处理**：未填写单价的自定义模型，是否统一按 `cost_usd = 0.0` + `pricing_unknown = true` 如实标记（而非套用默认假价格）？
