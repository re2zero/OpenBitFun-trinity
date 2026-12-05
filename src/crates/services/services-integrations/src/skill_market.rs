//! The skills.sh discovery API (the Skill market's `skills-sh` provider).
//!
//! Network access stays in the services layer: product assembly projects the
//! records into its wire items, but the HTTP client, TLS provider selection
//! and page-scrape description fallback live here (r7 T15 moved this out of
//! the desktop app command module so the GPUI web face can serve the same
//! market without a second client).

use regex::Regex;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use tokio::sync::RwLock;
use tokio::task::JoinSet;
use tokio::time::{timeout, Duration};

const MAX_DESCRIPTION_FETCH_TIMEOUT_SECS: u64 = 4;
const MAX_DESCRIPTION_FETCH_CONCURRENCY: usize = 6;
const MAX_DESCRIPTION_LEN: usize = 220;

static DESCRIPTION_CACHE: std::sync::OnceLock<RwLock<HashMap<String, String>>> =
    std::sync::OnceLock::new();

/// One discovery record before product-level field naming.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillMarketRecord {
    pub id: String,
    pub name: String,
    pub description: String,
    pub source: String,
    pub installs: u64,
    pub url: String,
    pub install_id: String,
}

#[derive(Debug, Clone, Deserialize)]
struct SkillSearchApiResponse {
    #[serde(default)]
    skills: Vec<SkillSearchApiItem>,
}

#[derive(Debug, Clone, Deserialize)]
struct SkillSearchApiItem {
    id: String,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    installs: u64,
}

/// Query the skills.sh search API and fill descriptions the API omitted from
/// the skill pages themselves.
pub async fn fetch_skills_sh(
    api_base: &str,
    api_token: &str,
    query: &str,
    limit: u32,
) -> Result<Vec<SkillMarketRecord>, String> {
    let base_url = api_base.trim_end_matches('/');
    let endpoint = format!("{}/api/search", base_url);

    openbitfun_services_core::tls_provider::ensure_ring_crypto_provider();
    let client = crate::reqwest_client_builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| "Failed to initialize marketplace client")?;
    let mut request = client
        .get(&endpoint)
        .query(&[("q", query), ("limit", &limit.to_string())]);
    if !api_token.trim().is_empty() {
        request = request.bearer_auth(api_token.trim());
    }
    let response = request
        .send()
        .await
        .map_err(|_| "Could not reach marketplace. Check the URL and network connection.")?;

    if !response.status().is_success() {
        return Err(format!(
            "Skill market request failed with status {}",
            response.status()
        ));
    }

    let payload: SkillSearchApiResponse = response
        .json()
        .await
        .map_err(|e| format!("Failed to decode skill market response: {}", e))?;

    let mut seen_install_ids: HashSet<String> = HashSet::new();
    let mut items = Vec::new();

    for raw in payload.skills {
        let source = raw.source.trim().to_string();
        let install_id = if source.is_empty() {
            if raw.id.contains('@') {
                raw.id.clone()
            } else {
                format!("{}@{}", raw.id, raw.name)
            }
        } else {
            format!("{}@{}", source, raw.name)
        };

        if !seen_install_ids.insert(install_id.clone()) {
            continue;
        }

        items.push(SkillMarketRecord {
            id: raw.id.clone(),
            name: raw.name,
            description: raw.description,
            source,
            installs: raw.installs,
            url: format!("{}/{}", base_url, raw.id.trim_start_matches('/')),
            install_id,
        });
    }

    fill_market_descriptions(&client, base_url, &mut items).await;

    Ok(items)
}

fn market_description_cache() -> &'static RwLock<HashMap<String, String>> {
    DESCRIPTION_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

async fn fill_market_descriptions(
    client: &reqwest::Client,
    base_url: &str,
    items: &mut [SkillMarketRecord],
) {
    let cache = market_description_cache();

    {
        let reader = cache.read().await;
        for item in items.iter_mut() {
            if !item.description.trim().is_empty() {
                continue;
            }
            if let Some(cached) = reader.get(&format!("{base_url}#{}", item.id)) {
                item.description = cached.clone();
            }
        }
    }

    let mut missing_ids = Vec::new();
    for item in items.iter() {
        if item.description.trim().is_empty() {
            missing_ids.push(item.id.clone());
        }
    }

    if missing_ids.is_empty() {
        return;
    }

    let mut join_set = JoinSet::new();
    let mut fetched = HashMap::new();

    for skill_id in missing_ids {
        let client_clone = client.clone();
        let page_url = format!("{}/{}", base_url, skill_id.trim_start_matches('/'));

        join_set.spawn(async move {
            let description = fetch_description_from_skill_page(&client_clone, &page_url).await;
            (skill_id, description)
        });

        if join_set.len() >= MAX_DESCRIPTION_FETCH_CONCURRENCY {
            if let Some(Ok((skill_id, Some(desc)))) = join_set.join_next().await {
                fetched.insert(skill_id, desc);
            }
        }
    }

    while let Some(result) = join_set.join_next().await {
        if let Ok((skill_id, Some(desc))) = result {
            fetched.insert(skill_id, desc);
        }
    }

    if fetched.is_empty() {
        return;
    }

    {
        let mut writer = cache.write().await;
        for (skill_id, description) in &fetched {
            writer.insert(format!("{base_url}#{skill_id}"), description.clone());
        }
    }

    for item in items.iter_mut() {
        if item.description.trim().is_empty() {
            if let Some(description) = fetched.get(&item.id) {
                item.description = description.clone();
            }
        }
    }
}

async fn fetch_description_from_skill_page(client: &reqwest::Client, page_url: &str) -> Option<String> {
    let response = timeout(
        Duration::from_secs(MAX_DESCRIPTION_FETCH_TIMEOUT_SECS),
        client.get(page_url).send(),
    )
    .await
    .ok()?
    .ok()?;

    if !response.status().is_success() {
        return None;
    }

    let html = timeout(
        Duration::from_secs(MAX_DESCRIPTION_FETCH_TIMEOUT_SECS),
        response.text(),
    )
    .await
    .ok()?
    .ok()?;

    extract_description_from_html(&html)
}

fn extract_description_from_html(html: &str) -> Option<String> {
    if let Some(prose_index) = html.find("class=\"prose") {
        let scope = &html[prose_index..];
        if let Some(p_start) = scope.find("<p>") {
            let content = &scope[p_start + 3..];
            if let Some(p_end) = content.find("</p>") {
                let raw = &content[..p_end];
                let normalized = normalize_html_text(raw);
                if !normalized.is_empty() {
                    return Some(limit_text_len(&normalized, MAX_DESCRIPTION_LEN));
                }
            }
        }
    }

    if let Some(twitter_desc) = extract_meta_content(html, "twitter:description") {
        let normalized = normalize_html_text(&twitter_desc);
        if is_meaningful_meta_description(&normalized) {
            return Some(limit_text_len(&normalized, MAX_DESCRIPTION_LEN));
        }
    }

    None
}

fn extract_meta_content(html: &str, key: &str) -> Option<String> {
    let pattern = format!(r#"<meta name="{}" content="([^"]+)""#, regex::escape(key));
    let re = Regex::new(&pattern).ok()?;
    let caps = re.captures(html)?;
    Some(caps.get(1)?.as_str().to_string())
}

fn normalize_html_text(raw: &str) -> String {
    let without_tags = if let Ok(re) = Regex::new(r"<[^>]+>") {
        re.replace_all(raw, " ").into_owned()
    } else {
        raw.to_string()
    };

    without_tags
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

fn is_meaningful_meta_description(text: &str) -> bool {
    let lower = text.to_lowercase();
    if lower.is_empty() {
        return false;
    }

    if lower == "discover and install skills for ai agents." {
        return false;
    }

    !lower.starts_with("install the ")
}

fn limit_text_len(text: &str, max_len: usize) -> String {
    if text.chars().count() <= max_len {
        return text.to_string();
    }

    let mut truncated: String = text.chars().take(max_len).collect();
    truncated.push_str("...");
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions_prefer_the_prose_block() {
        let html =
            r#"<html><div class="prose max-w-none"><p>Code review&nbsp;assistant</p></div></html>"#;
        assert_eq!(
            extract_description_from_html(html).as_deref(),
            Some("Code review&nbsp;assistant")
        );
    }

    #[test]
    fn descriptions_fall_back_to_meaningful_meta_tags_only() {
        let html = r#"<html><head><meta name="twitter:description" content="A skill that reviews diffs"></head></html>"#;
        assert_eq!(
            extract_description_from_html(html).as_deref(),
            Some("A skill that reviews diffs")
        );
        let generic = r#"<html><head><meta name="twitter:description" content="Discover and install skills for AI agents."></head></html>"#;
        assert!(extract_description_from_html(generic).is_none());
    }

    #[test]
    fn html_text_normalization_collapses_whitespace_and_entities() {
        let normalized = normalize_html_text("<b>a &amp; b</b>\n  c");
        assert_eq!(normalized, "a & b c");
    }

    #[test]
    fn long_descriptions_are_bounded() {
        let text = "x".repeat(MAX_DESCRIPTION_LEN + 10);
        let limited = limit_text_len(&text, MAX_DESCRIPTION_LEN);
        assert_eq!(limited.chars().count(), MAX_DESCRIPTION_LEN + 3);
        assert!(limited.ends_with("..."));
    }
}
