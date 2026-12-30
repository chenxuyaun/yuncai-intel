use std::fs;
use std::path::Path;

#[test]
#[allow(clippy::disallowed_methods)]
fn domain_core_has_zero_io_dependencies() {
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let content = fs::read_to_string(&manifest_path).expect("read domain-core Cargo.toml");
    let forbidden = [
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
        "infra-model-router",
        "infra-wechat",
        "infra-clickhouse",
        "infra-ssrf",
    ];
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
            let dep = key.trim().trim_end_matches(".workspace").trim_matches('"');
            assert!(
                !forbidden.contains(&dep),
                "domain-core must stay zero-I/O, forbidden dep found: {dep}"
            );
        }
    }
}

#[test]
#[allow(clippy::disallowed_methods)]
fn wechat_adapter_physically_lacks_freepublish_endpoint() {
    let wechat_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../infra-wechat/src/lib.rs");
    let content = fs::read_to_string(&wechat_src).expect("read infra-wechat/src/lib.rs");
    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        assert!(
            !trimmed.contains("/cgi-bin/freepublish"),
            "forbidden freepublish endpoint literal found at line {}: {trimmed}",
            idx + 1
        );
    }
}

#[test]
fn authority_tier_classifies_academic_and_package_registries_as_t1() {
    use domain_core::SourceAuthorityTier;
    assert_eq!(
        SourceAuthorityTier::classify_url("https://zenodo.org/records/22731505"),
        SourceAuthorityTier::Tier1Official
    );
    assert_eq!(
        SourceAuthorityTier::classify_url("https://crates.io/crates/harness-rs-sensors-common"),
        SourceAuthorityTier::Tier1Official
    );
    assert_eq!(
        SourceAuthorityTier::classify_url("https://arxiv.org/abs/2501.00001"),
        SourceAuthorityTier::Tier1Official
    );
    assert_eq!(
        SourceAuthorityTier::classify_url("https://www.infoq.com/articles/rust-ai"),
        SourceAuthorityTier::Tier2Mainstream
    );
    assert_eq!(
        SourceAuthorityTier::classify_url("https://www.reddit.com/r/rust"),
        SourceAuthorityTier::Tier4Community
    );
}
