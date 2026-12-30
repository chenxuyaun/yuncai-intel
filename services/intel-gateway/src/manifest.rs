use serde::Serialize;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
pub struct CrateInfo {
    pub name: String,
    pub path: String,
    pub layer: &'static str, // "service" | "core" | "contract" | "adapter" | "infra"
    pub deps: Vec<String>,
    pub zero_io: bool,
    pub loc: usize,
    pub files: usize,
    pub description: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArchitectureManifest {
    pub workspace: &'static str,
    pub crates: Vec<CrateInfo>,
    pub crate_count: usize,
    pub edge_count: usize,
    pub fitness: FitnessChecks,
}

#[derive(Debug, Clone, Serialize)]
pub struct FitnessChecks {
    pub domain_core_zero_io: bool,
    pub freepublish_absent: bool,
    pub forbidden_domain_deps: Vec<String>,
    pub freepublish_hits: Vec<String>,
}

const IO_BLACKLIST: &[&str] = &[
    "tokio",
    "sqlx",
    "reqwest",
    "tonic",
    "async-nats",
    "hyper",
    "axum",
    "infra-postgres",
    "infra-nats",
    "infra-seaweedfs",
    "infra-deepseek",
    "infra-wechat",
    "infra-clickhouse",
    "infra-ssrf",
];

fn describe_crate(name: &str) -> (&'static str, &'static str) {
    match name {
        "intel-gateway" => ("service", "Axum BFF · OpenAPI 3.1 · SSE/WS · 脱敏出口"),
        "intel-orchestrator" => ("service", "tonic gRPC · DAG 调度 · 4D 预算与检查点"),
        "intel-ingestor" => ("service", "tonic gRPC · 搜索采集 · SSRF 护栏 · Outbox"),
        "intel-decomposer" => ("service", "NATS Pull 消费 · 清洗去重 · 逐字核验"),
        "domain-core" => ("core", "纯领域模型 · 核验/SimHash/矛盾/引用审计"),
        "shared-kernel" => ("core", "Ed25519 审批 · 4D 预算 · SHA-256 哈希链"),
        "ports" => ("contract", "6 大六边形 async trait 端口契约"),
        "contracts-proto" => ("contract", "protox 纯 Rust 编译 gRPC Proto3 契约"),
        "obs-telemetry" => ("infra", "JSON 结构化追踪 · W3C traceparent"),
        "infra-postgres" => ("adapter", "PG18 SQLx 事务仓储 · Outbox · 审计链"),
        "infra-nats" => ("adapter", "JetStream 事件流 · 去重 · DLQ 死信"),
        "infra-seaweedfs" => ("adapter", "S3 REST Bronze 桶 · Zstd 压缩快照"),
        "infra-deepseek" => ("adapter", "搜索/抓取/无截断流式对话 · 429 退避"),
        "infra-wechat" => ("adapter", "Single-flight Token · 仅 draft/add"),
        "infra-clickhouse" => ("adapter", "RowBinary 批量写入（DORMANT 可选）"),
        "infra-ssrf" => ("adapter", "自定义 DNS 解析器 · 私网/元数据拦截"),
        _ => ("adapter", "workspace crate"),
    }
}

fn find_workspace_root() -> Option<PathBuf> {
    let candidates = [
        PathBuf::from("."),
        PathBuf::from(".."),
        PathBuf::from("../.."),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."),
    ];
    for c in candidates {
        if c.join("crates").is_dir() && c.join("services").is_dir() {
            return Some(c);
        }
    }
    None
}

fn count_rs_stats(dir: &Path) -> (usize, usize) {
    let mut files = 0usize;
    let mut loc = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else { continue };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                files += 1;
                if let Ok(text) = fs::read_to_string(&p) {
                    loc += text.lines().count();
                }
            }
        }
    }
    (files, loc)
}

fn parse_deps_from_cargo_toml(content: &str, known: &BTreeSet<String>, include_io_check: bool) -> Vec<String> {
    let mut deps = BTreeSet::new();
    let mut in_deps = false;
    for raw in content.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_deps = line == "[dependencies]";
            continue;
        }
        if !in_deps || line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, _)) = line.split_once('=') {
            let raw_key = key.trim().trim_matches('"');
            let dep_name = raw_key
                .strip_suffix(".workspace")
                .or_else(|| raw_key.split('.').next())
                .unwrap_or(raw_key)
                .trim_matches('"')
                .to_string();
            if known.contains(&dep_name) || (include_io_check && IO_BLACKLIST.contains(&dep_name.as_str())) {
                deps.insert(dep_name);
            }
        }
    }
    deps.into_iter().collect()
}

pub fn build_live_manifest() -> ArchitectureManifest {
    let Some(root) = find_workspace_root() else {
        return ArchitectureManifest {
            workspace: "apps/yuncai-intel",
            crates: Vec::new(),
            crate_count: 0,
            edge_count: 0,
            fitness: FitnessChecks {
                domain_core_zero_io: false,
                freepublish_absent: false,
                forbidden_domain_deps: vec!["workspace root not found".into()],
                freepublish_hits: Vec::new(),
            },
        };
    };

    let mut dirs: Vec<(String, String, PathBuf)> = Vec::new();
    for bucket in ["services", "crates"] {
        let bdir = root.join(bucket);
        if let Ok(entries) = fs::read_dir(&bdir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() && p.join("Cargo.toml").is_file() {
                    let name = e.file_name().to_string_lossy().to_string();
                    dirs.push((name.clone(), format!("{bucket}/{name}"), p));
                }
            }
        }
    }
    dirs.sort_by(|a, b| a.0.cmp(&b.0));

    let known: BTreeSet<String> = dirs.iter().map(|(n, _, _)| n.clone()).collect();
    let mut crates = Vec::new();
    let mut forbidden_domain_deps = Vec::new();
    let mut freepublish_hits = Vec::new();
    let mut edge_count = 0usize;

    for (name, rel, path) in &dirs {
        let cargo_toml = fs::read_to_string(path.join("Cargo.toml")).unwrap_or_default();
        let ws_deps = parse_deps_from_cargo_toml(&cargo_toml, &known, false);
        edge_count += ws_deps.len();

        let (layer, description) = describe_crate(name);
        let (files, loc) = count_rs_stats(&path.join("src"));
        let mut zero_io = false;
        if name == "domain-core" {
            let checked = parse_deps_from_cargo_toml(&cargo_toml, &BTreeSet::new(), true);
            forbidden_domain_deps = checked;
            zero_io = forbidden_domain_deps.is_empty();
        }

        // Scan infra-wechat source for forbidden live-publish endpoints
        if name == "infra-wechat" {
            let mut stack = vec![path.join("src")];
            while let Some(d) = stack.pop() {
                if let Ok(entries) = fs::read_dir(&d) {
                    for e in entries.flatten() {
                        let p = e.path();
                        if p.is_dir() {
                            stack.push(p);
                        } else if p.extension().and_then(|x| x.to_str()) == Some("rs")
                            && let Ok(text) = fs::read_to_string(&p)
                        {
                            for (idx, line) in text.lines().enumerate() {
                                let trimmed = line.trim();
                                if trimmed.contains("/cgi-bin/freepublish")
                                    && !trimmed.starts_with("//")
                                    && !trimmed.contains("assert!")
                                    && !trimmed.contains("contains(")
                                {
                                    freepublish_hits.push(format!("{}:{}", p.display(), idx + 1));
                                }
                            }
                        }
                    }
                }
            }
        }

        crates.push(CrateInfo {
            name: name.clone(),
            path: rel.clone(),
            layer,
            deps: ws_deps,
            zero_io,
            loc,
            files,
            description,
        });
    }

    let domain_core_zero_io = forbidden_domain_deps.is_empty();
    let freepublish_absent = freepublish_hits.is_empty();

    ArchitectureManifest {
        workspace: "apps/yuncai-intel",
        crate_count: crates.len(),
        edge_count,
        crates,
        fitness: FitnessChecks {
            domain_core_zero_io,
            freepublish_absent,
            forbidden_domain_deps,
            freepublish_hits,
        },
    }
}
