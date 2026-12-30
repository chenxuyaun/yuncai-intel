use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::LazyLock;

struct Rule {
    category: &'static str,
    regex: Regex,
    replacement: &'static str,
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    vec![
        Rule {
            category: "URL_SECRET",
            regex: Regex::new(
                r#"(?i)([?&](?:access_token|authorizer_access_token|appsecret|token|api_key|key|sig|signature|X-Amz-Signature|X-Amz-Credential)=)[^&\s"'<>]+"#,
            )
            .expect("valid url secret regex"),
            replacement: "${1}[REDACTED:URL_SECRET]",
        },
        Rule {
            category: "AUTH",
            regex: Regex::new(r#"(?i)(Bearer\s+|Basic\s+|Cookie:\s*|Set-Cookie:\s*)[^\r\n"';]+"#)
                .expect("valid auth regex"),
            replacement: "${1}[REDACTED:AUTH]",
        },
        Rule {
            category: "KEY",
            regex: Regex::new(
                r#"sk-[A-Za-z0-9_-]{16,}|AKIA[0-9A-Z]{16}|-----BEGIN [A-Z ]+ PRIVATE KEY-----[\s\S]*?-----END [A-Z ]+ PRIVATE KEY-----"#,
            )
            .expect("valid key regex"),
            replacement: "[REDACTED:KEY]",
        },
        Rule {
            category: "PASS",
            regex: Regex::new(r#"(postgres|postgresql|nats|redis|http|https)://([^:/@\s]+):([^@\s]+)@"#)
                .expect("valid dsn regex"),
            replacement: "${1}://${2}:[REDACTED:PASS]@",
        },
        Rule {
            category: "INTERNAL_IP",
            regex: Regex::new(r#"\b(169\.254\.169\.254)\b"#).expect("valid metadata ip regex"),
            replacement: "[BLOCKED_METADATA]",
        },
    ]
});

static SENSITIVE_KEYS: &[&str] = &[
    "password",
    "secret",
    "appsecret",
    "api_key",
    "apikey",
    "access_token",
    "authorization",
    "cookie",
    "set-cookie",
    "private_key",
    "ed25519_key",
];

#[derive(Debug, Default, Serialize)]
pub struct RedactionSummary {
    pub masked_count: usize,
    pub categories: Vec<String>,
}

pub fn redact_json_value(val: &mut Value) -> RedactionSummary {
    let mut count = 0usize;
    let mut cats = BTreeSet::new();
    redact_inner(val, &mut count, &mut cats);
    RedactionSummary {
        masked_count: count,
        categories: cats.into_iter().collect(),
    }
}

fn redact_inner(val: &mut Value, count: &mut usize, cats: &mut BTreeSet<String>) {
    match val {
        Value::String(s) => {
            let mut next = s.clone();
            for rule in RULES.iter() {
                if rule.regex.is_match(&next) {
                    let matches = rule.regex.find_iter(&next).count();
                    next = rule.regex.replace_all(&next, rule.replacement).into_owned();
                    *count += matches.max(1);
                    cats.insert(rule.category.to_string());
                }
            }
            *s = next;
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                redact_inner(item, count, cats);
            }
        }
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                let lk = k.to_ascii_lowercase();
                if SENSITIVE_KEYS.iter().any(|sk| lk == *sk || lk.ends_with(&format!("_{sk}"))) {
                    *v = Value::String("[REDACTED:FIELD]".into());
                    *count += 1;
                    cats.insert("SENSITIVE_FIELD".into());
                } else {
                    redact_inner(v, count, cats);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_sensitive_fields_keys_and_metadata_ips() {
        let mut payload = serde_json::json!({
            "api_key": "must-be-masked",
            "nested": {
                "note": "Authorization sk-1234567890abcdefghijklmnop and http://169.254.169.254/latest/meta-data"
            }
        });
        let summary = redact_json_value(&mut payload);
        assert!(summary.masked_count >= 2);
        assert_eq!(payload["api_key"], "[REDACTED:FIELD]");
        let note = payload["nested"]["note"].as_str().unwrap();
        assert!(!note.contains("sk-1234567890"));
        assert!(!note.contains("169.254.169.254"));
    }
}
