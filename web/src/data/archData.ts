export type ImplStatus = 'LIVE' | 'DORMANT' | 'PLANNED';
export type RuntimeStatus = 'done' | 'active' | 'wait' | 'error' | 'skipped' | 'idle' | 'dormant' | 'planned';
export type ViewLens = 'trace' | 'deployment' | 'crates';

export interface ArchNodeDef {
  id: string;
  lane: 'L1' | 'L2' | 'L3';
  name: string;
  subtitle: string;
  endpoint: string;
  port?: number;
  icon:
    | 'gateway'
    | 'workflow'
    | 'download-cloud'
    | 'database'
    | 'database-zap'
    | 'message-queue'
    | 'git-branch'
    | 'book-open'
    | 'lock'
    | 'pen-line'
    | 'shield-check'
    | 'message-circle';
  accent: 'blue' | 'purple' | 'teal' | 'green' | 'amber' | 'pink' | 'red';
  solution: string;
  solves: string;
  abstraction: string;
  whyNot: string;
  invariant: string;
  tech: string[];
  crates: string[];
  checkpointNames: string[];
  sseIds: string[];
  implStatus: ImplStatus;
  col: number;
  row: number;
}

export interface ArchEdgeDef {
  id: string;
  from: string;
  to: string;
  label: string;
  kind?: 'primary' | 'cross' | 'bypass';
  sourceHandle?: 'right' | 'bottom' | 'left';
  targetHandle?: 'left' | 'top' | 'right';
}

export interface LaneDef {
  id: 'L1' | 'L2' | 'L3';
  tag: string;
  title: string;
  en: string;
  bg: string;
  border: string;
  badgeBg: string;
  badgeInk: string;
}

export const LANES: LaneDef[] = [
  {
    id: 'L1',
    tag: 'L1',
    title: '控制面',
    en: 'Control Plane · 入口与编排',
    bg: '#EFF6FF',
    border: '#BFDBFE',
    badgeBg: '#2563EB',
    badgeInk: '#FFFFFF',
  },
  {
    id: 'L2',
    tag: 'L2',
    title: '异步事件面',
    en: 'Async Event Plane · 解耦与可靠投递',
    bg: '#F0FDF4',
    border: '#BBF7D0',
    badgeBg: '#16A34A',
    badgeInk: '#FFFFFF',
  },
  {
    id: 'L3',
    tag: 'L3',
    title: '可信输出面',
    en: 'Trusted Output Plane · 证据与生成',
    bg: '#FFFBEB',
    border: '#FDE68A',
    badgeBg: '#D97706',
    badgeInk: '#FFFFFF',
  },
];

export const ARCH_NODES: ArchNodeDef[] = [
  // L1 Control Plane
  {
    id: 'gateway',
    lane: 'L1',
    name: 'intel-gateway',
    subtitle: 'BFF 统一网关',
    endpoint: ':8088 · Axum HTTP/SSE/WS',
    port: 8088,
    icon: 'gateway',
    accent: 'blue',
    solution: 'BFF 统一网关 + 只读 MCP + 服务端脱敏',
    solves: '隔离 gRPC 内部拓扑，防密钥泄漏到前端',
    abstraction: 'GatewayState · HealthDto · RedactedPayload',
    whyNot: '不让前端直连内部 gRPC 或各自维护多套鉴权与脱敏规则。',
    invariant: '物理不暴露任何写草稿/群发 MCP 工具；出口强制 regex 与字段白名单脱敏。',
    tech: ['Axum 0.8', 'OpenAPI 3.1', 'SSE/WS'],
    crates: ['intel-gateway', 'contracts-proto', 'infra-postgres', 'obs-telemetry'],
    checkpointNames: [],
    sseIds: [],
    implStatus: 'LIVE',
    col: 0,
    row: 0,
  },
  {
    id: 'orchestrator',
    lane: 'L1',
    name: 'intel-orchestrator',
    subtitle: 'DAG 编排器',
    endpoint: ':50052 · tonic gRPC',
    port: 50052,
    icon: 'workflow',
    accent: 'purple',
    solution: 'DAG 状态机 + 四维硬预算 + 分叉重写',
    solves: '防多智能体失控烧钱与无限循环',
    abstraction: 'WorkflowRun · BudgetPolicy · AgentCheckpoint',
    whyNot: '不把编排塞进前端或单轮 Chat：无状态脚本难以做断点追踪与预算熔断。',
    invariant: 'Turns / ToolCalls / Tokens / USD 四维任一越界立即熔断；分叉不重复抓网。',
    tech: ['tonic gRPC', 'protox', 'Tokio'],
    crates: ['intel-orchestrator', 'contracts-proto', 'shared-kernel', 'domain-core'],
    checkpointNames: ['fork_from_bundle'],
    sseIds: ['plan', 'fork', 'pipeline'],
    implStatus: 'LIVE',
    col: 1,
    row: 0,
  },
  {
    id: 'ingestor',
    lane: 'L1',
    name: 'intel-ingestor',
    subtitle: '多源采集器',
    endpoint: ':50051 · tonic gRPC',
    port: 50051,
    icon: 'download-cloud',
    accent: 'teal',
    solution: 'SSRF 防护采集 + 搜索/抓取端口抽象',
    solves: '阻断内网探测，隔离外部搜索供应商',
    abstraction: 'SearchPort · FetchPort · RawSnapshot',
    whyNot: '不直接暴露裸 reqwest 抓取：恶意重定向可能探测 169.254.169.254 元数据服务。',
    invariant: '自定义 DNS 拦截私网/回环/CGNAT/云元数据，且跳转 ≤5 次逐跳复核。',
    tech: ['reqwest', 'DNS SSRF Guard', 'DeepSeek'],
    crates: ['intel-ingestor', 'infra-ssrf', 'infra-deepseek', 'infra-seaweedfs'],
    checkpointNames: ['collect'],
    sseIds: ['collect'],
    implStatus: 'LIVE',
    col: 2,
    row: 0,
  },
  {
    id: 'seaweedfs',
    lane: 'L1',
    name: 'SeaweedFS Bronze',
    subtitle: '内容寻址对象存储',
    endpoint: ':8333 · S3 intel-bronze',
    port: 8333,
    icon: 'database',
    accent: 'amber',
    solution: 'Bronze 青铜层 Zstd 压缩不可变快照',
    solves: '网页变更或下线后仍可复查原始底稿',
    abstraction: 'SnapshotStorePort · s3_bronze_uri',
    whyNot: '选 SeaweedFS 而非 MinIO CE：轻量化 S3 REST，单机部署占用极低且避开上游停更风险。',
    invariant: '按租户 + content_sha256 寻址；非 2xx 响亮报错，绝不静默丢弃。',
    tech: ['SeaweedFS', 'Zstd', 'SHA-256'],
    crates: ['infra-seaweedfs', 'ports'],
    checkpointNames: [],
    sseIds: [],
    implStatus: 'LIVE',
    col: 3,
    row: 0,
  },

  // L2 Async Event Plane
  {
    id: 'outbox',
    lane: 'L2',
    name: 'PG18 Outbox',
    subtitle: '数据库发件箱',
    endpoint: ':5439 · SQLx ACID TX',
    port: 5439,
    icon: 'database-zap',
    accent: 'blue',
    solution: 'Transactional Outbox + Relay 轮询中继',
    solves: '杜绝双写丢失与跨服务状态脑裂',
    abstraction: 'OutboxEvent · published_at · attempts',
    whyNot: '单机至中量级场景 PG18 + JetStream 足够可靠，省去独立维护 Kafka 集群的运维成本。',
    invariant: '业务行与发件箱同事务 COMMIT；FOR UPDATE SKIP LOCKED 并发安全。',
    tech: ['PostgreSQL 18', 'uuidv7()', 'SKIP LOCKED'],
    crates: ['infra-postgres', 'domain-core'],
    checkpointNames: [],
    sseIds: [],
    implStatus: 'LIVE',
    col: 0,
    row: 1,
  },
  {
    id: 'nats',
    lane: 'L2',
    name: 'NATS JetStream',
    subtitle: '持久消息队列',
    endpoint: ':4222 / :8222 · Pull',
    port: 4222,
    icon: 'message-queue',
    accent: 'teal',
    solution: '持久事件流 + 消息去重 + DLQ 死信',
    solves: '削峰解耦，消费端宕机重启后不丢消息',
    abstraction: 'NatsBus · decomposer_v1 Consumer',
    whyNot: '选 JetStream 而非 Kafka：无 JVM/KRaft 负担，原生支持 Nats-Msg-Id 去重与 Pull 消费。',
    invariant: 'MaxDeliver=5 失败自动转 STREAM_DLQ，重启从 ack_floor 续跑。',
    tech: ['NATS 2.11', 'async-nats', 'STREAM_DLQ'],
    crates: ['infra-nats', 'ports'],
    checkpointNames: [],
    sseIds: [],
    implStatus: 'LIVE',
    col: 1,
    row: 1,
  },
  {
    id: 'decomposer',
    lane: 'L2',
    name: 'intel-decomposer',
    subtitle: '异步解构 Worker',
    endpoint: 'Pull Worker · STREAM_RAW',
    icon: 'git-branch',
    accent: 'green',
    solution: 'SimHash 去重 + UTF-8 分块 + LLM 抽取',
    solves: '重复投递不重入，消化长文解析重计算',
    abstraction: 'CleanedDocument · DocumentChunk · ExtractionBatch',
    whyNot: '不与采集同步串行：慢网页和模型限流会拖垮 gRPC 采集吞吐。',
    invariant: 'processed_events 记录幂等键；以 snapshot_id 防重。',
    tech: ['SimHash', 'UTF-8 Chunk', 'JSON Extract'],
    crates: ['intel-decomposer', 'domain-core', 'infra-nats', 'infra-deepseek'],
    checkpointNames: ['decompose_and_verify'],
    sseIds: ['decompose'],
    implStatus: 'LIVE',
    col: 2,
    row: 1,
  },
  {
    id: 'kb',
    lane: 'L2',
    name: 'PG18 知识库',
    subtitle: '向量与事实核验库',
    endpoint: ':5439 · pgvector halfvec',
    port: 5439,
    icon: 'book-open',
    accent: 'teal',
    solution: 'verbatim_quote 逐字回查 + >15% 矛盾检测',
    solves: '拒绝模型脑补引句，沉淀可核验事实',
    abstraction: 'Entity · Claim · ExtractedMetric · Contradiction',
    whyNot: '不直接把 LLM 摘要当真相：每条引句必须命中原文分块字符子串。',
    invariant: '仅 quote_verified=true 的断言可进入下游冻结证据包。',
    tech: ['PG18', 'pgvector', 'domain-core'],
    crates: ['infra-postgres', 'domain-core'],
    checkpointNames: [],
    sseIds: [],
    implStatus: 'LIVE',
    col: 3,
    row: 1,
  },

  // L3 Trusted Output Plane
  {
    id: 'evidence',
    lane: 'L3',
    name: '不可变证据包',
    subtitle: '证据锁定快照',
    endpoint: 'SHA-256 · Frozen Bundle',
    icon: 'lock',
    accent: 'teal',
    solution: '先冻结 [E1..E#] 证据卡再开始成稿',
    solves: '防写作期证据漂移，分叉对比零采集成本',
    abstraction: 'FrozenEvidenceBundle · NumberedEvidence',
    whyNot: '不在成稿时实时再搜：动态网页会让同一选题的两版改写失掉统一基准。',
    invariant: 'bundle_sha256 锁定后不可原地篡改，所有 Fork 共享同一份快照。',
    tech: ['domain-core 零 I/O', 'SHA-256'],
    crates: ['domain-core'],
    checkpointNames: [],
    sseIds: ['freeze'],
    implStatus: 'LIVE',
    col: 0,
    row: 2,
  },
  {
    id: 'writer',
    lane: 'L3',
    name: '流式主笔 Agent',
    subtitle: '受限写作与审计',
    endpoint: 'DeepSeek SSE · 无截断',
    icon: 'pen-line',
    accent: 'purple',
    solution: '稳定前缀缓存 + 逐句引用覆盖率审计',
    solves: '自动揪出虚构 [E#] 引用，避免长文截断',
    abstraction: 'LlmPort · ArticleDraft · valid/invalid_citations',
    whyNot: '不硬设 max_tokens 上限，不靠提示词「祈祷模型别编编号」——用纯代码审计兜底。',
    invariant: '引用审计在 domain-core 纯函数执行，虚构编号明确标红上报。',
    tech: ['SSE Stream', 'Prompt Cache', 'Citation Audit'],
    crates: ['infra-model-router', 'domain-core', 'ports'],
    checkpointNames: ['draft_and_review'],
    sseIds: ['draft'],
    implStatus: 'LIVE',
    col: 1,
    row: 2,
  },
  {
    id: 'ed25519',
    lane: 'L3',
    name: 'Ed25519 审批闸门',
    subtitle: '密码学签名盾',
    endpoint: 'article_sha256 · Audit Chain',
    icon: 'shield-check',
    accent: 'amber',
    solution: 'Ed25519 令牌绑定正文哈希 + 哈希审计链',
    solves: '正文每改一字旧审批立即自动失效',
    abstraction: 'ApprovalAuthority · HumanApprovalToken · AuditLogEntry',
    whyNot: '不用布尔值 is_approved=true 存库：改稿后布尔字段极易被误复用形成越权发布。',
    invariant: 'audit_log_chain 只追加不更新；prev_entry_hash 串联防篡改。',
    tech: ['ed25519-dalek', 'SHA-256 Chain'],
    crates: ['shared-kernel', 'infra-postgres', 'infra-model-router'],
    checkpointNames: ['verify_and_review'],
    sseIds: ['approval'],
    implStatus: 'LIVE',
    col: 2,
    row: 2,
  },
  {
    id: 'wechat-draft',
    lane: 'L3',
    name: '公众号草稿箱',
    subtitle: 'Draft-Only 适配器',
    endpoint: 'POST /cgi-bin/draft/add',
    icon: 'message-circle',
    accent: 'green',
    solution: 'Single-flight Token + 仅实现草稿接口',
    solves: '代码层物理消除误发/群发风险',
    abstraction: 'PublisherPort · WeChatDraftPublisher',
    whyNot: '绝不把 freepublish 放进配置开关——只要代码里存在，就可能被错误调用。',
    invariant: 'CI 与清单扫描断言生产代码零 /cgi-bin/freepublish 字面量。',
    tech: ['Single-flight', 'Draft-Only', 'CDN Upload'],
    crates: ['infra-wechat', 'ports'],
    checkpointNames: [],
    sseIds: ['publish_draft'],
    implStatus: 'LIVE',
    col: 3,
    row: 2,
  },
];

export const ARCH_EDGES: ArchEdgeDef[] = [
  { id: 'e1', from: 'gateway', to: 'orchestrator', label: 'gRPC', sourceHandle: 'right', targetHandle: 'left' },
  { id: 'e2', from: 'orchestrator', to: 'ingestor', label: 'dispatch', sourceHandle: 'right', targetHandle: 'left' },
  { id: 'e3', from: 'ingestor', to: 'seaweedfs', label: 'S3 .zst', sourceHandle: 'right', targetHandle: 'left' },
  { id: 'e4', from: 'seaweedfs', to: 'outbox', label: 'ACID 登记', kind: 'cross', sourceHandle: 'bottom', targetHandle: 'top' },
  { id: 'e5', from: 'outbox', to: 'nats', label: 'Relay·Poll', sourceHandle: 'right', targetHandle: 'left' },
  { id: 'e6', from: 'nats', to: 'decomposer', label: 'ACK', sourceHandle: 'right', targetHandle: 'left' },
  { id: 'e7', from: 'decomposer', to: 'kb', label: 'claims', sourceHandle: 'right', targetHandle: 'left' },
  { id: 'e8', from: 'kb', to: 'evidence', label: 'freeze', kind: 'cross', sourceHandle: 'bottom', targetHandle: 'top' },
  { id: 'e9', from: 'evidence', to: 'writer', label: 'evidence-pack', sourceHandle: 'right', targetHandle: 'left' },
  { id: 'e10', from: 'writer', to: 'ed25519', label: 'sha256', sourceHandle: 'right', targetHandle: 'left' },
  { id: 'e11', from: 'ed25519', to: 'wechat-draft', label: 'draft/add', sourceHandle: 'right', targetHandle: 'left' },
];

export interface ExtraComponent {
  id: string;
  name: string;
  zone: 'edge' | 'compute' | 'data' | 'external';
  port?: string;
  implStatus: ImplStatus;
  solution: string;
  solves: string;
  flag: string;
}

export const DEPLOY_EXTRAS: ExtraComponent[] = [
  {
    id: 'clickhouse',
    name: 'ClickHouse OLAP',
    zone: 'data',
    port: '可选 --profile olap',
    implStatus: 'DORMANT',
    solution: 'RowBinary 批量分析适配器（已实现未启用）',
    solves: '未来承载主题脉搏时序与 p50/p95 回归热力图',
    flag: 'CLICKHOUSE_URL 未配置',
  },
  {
    id: 'pg-rls',
    name: 'PG18 多租户 RLS',
    zone: 'data',
    port: 'tenant_id 已预留',
    implStatus: 'DORMANT',
    solution: '数据库行级隔离策略（表字段已就绪）',
    solves: '防止未来多租户场景跨租户越权读取追踪载荷',
    flag: '当前为单租户开发态',
  },
  {
    id: 'otlp',
    name: 'OTLP Collector',
    zone: 'external',
    port: '规划中',
    implStatus: 'PLANNED',
    solution: '统一跨服务 Trace 采集与 redactionprocessor',
    solves: '将现有结构化日志 + traceparent 升级为全链路分布式追踪',
    flag: '尚未接入容器',
  },
  {
    id: 'rmcp',
    name: 'rmcp 官方 SDK',
    zone: 'edge',
    port: '当前为无状态 HTTP /mcp',
    implStatus: 'PLANNED',
    solution: '以官方 Rust MCP SDK 托管只读工具目录',
    solves: '自动同步 MCP Schema 进 architecture.manifest.json',
    flag: '路线图预留',
  },
];

export const WALKTHROUGH_STEPS: { nodeId: string; title: string; note: string }[] = [
  { nodeId: 'gateway', title: '唯一入口 & 出口脱敏', note: '前端与 MCP 只面对 intel-gateway，服务端自动遮蔽密钥、DSN 密码与查询串 Token。' },
  { nodeId: 'orchestrator', title: '四维硬预算控制', note: '把 Turns / ToolCalls / Tokens / USD 锁进状态机，越界即熔断。' },
  { nodeId: 'ingestor', title: 'SSRF 护栏采集', note: '自定义 DNS 解析器阻断内网与云元数据地址，防止恶意重定向。' },
  { nodeId: 'seaweedfs', title: '不可变青铜层快照', note: '网页正文 Zstd 压缩按 SHA-256 存入 SeaweedFS，网页下线也可回溯。' },
  { nodeId: 'outbox', title: '事务发件箱防双写', note: '业务表与事件同事务 COMMIT，后台 Relay 用 SKIP LOCKED 安全投递。' },
  { nodeId: 'nats', title: 'JetStream 与死信队列', note: '消息 ID 去重 + MaxDeliver=5 入 STREAM_DLQ，重启从 ack_floor 续跑。' },
  { nodeId: 'decomposer', title: '无状态拆解与幂等', note: 'SimHash 去重 + UTF-8 分块 + LLM 抽取，重复投递也不会重复入库。' },
  { nodeId: 'kb', title: '原文逐字回查', note: '所有引句必须在对应原文分块里真实命中，拒绝大模型脑补。' },
  { nodeId: 'evidence', title: '冻结不可变证据包', note: '生成 [E1..E#] 编号并锁定 bundle_sha256，支持零成本分叉重写。' },
  { nodeId: 'writer', title: '流式成稿与引用审计', note: '无硬 max_tokens 截断，纯领域代码逐一揪出虚构或越界引用编号。' },
  { nodeId: 'ed25519', title: 'Ed25519 审批硬闸门', note: '签名与 article_sha256 绑定，改稿一字旧审批自动失效，并追加审计链。' },
  { nodeId: 'wechat-draft', title: '物理阻断群发', note: '适配器仅实现草稿箱接口，代码层面物理不存在 freepublish。' },
];
