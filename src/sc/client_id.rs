use anyhow::{Context, Result, anyhow};
use regex::Regex;
use reqwest::Client;

/// Extract a fresh public `client_id` from SoundCloud's web frontend JS bundles.
pub async fn extract_web_client_id(http: &Client, web_base_url: &str) -> Result<String> {
    let home_url = web_base_url.trim_end_matches('/');
    let html = http
        .get(home_url)
        .send()
        .await
        .context("failed fetching soundcloud home page")?
        .error_for_status()
        .context("soundcloud home page returned HTTP error")?
        .text()
        .await
        .context("failed reading soundcloud home page body")?;

    let script_urls = parse_script_urls(&html, home_url);
    if script_urls.is_empty() {
        return Err(anyhow!(
            "no JS bundle script URLs found on soundcloud homepage"
        ));
    }

    // SoundCloud typically puts the app bundle carrying `client_id` in the last few scripts.
    for url in script_urls.into_iter().rev() {
        let Ok(resp) = http.get(&url).send().await else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(js) = resp.text().await else {
            continue;
        };
        if let Some(id) = find_client_id_in_js(&js) {
            return Ok(id);
        }
    }

    Err(anyhow!(
        "could not locate a SoundCloud web client_id in frontend JS bundles"
    ))
}

pub fn parse_script_urls(html: &str, base_url: &str) -> Vec<String> {
    let re = Regex::new(r#"<script[^>]+src=["']([^"']+\.js[^"']*)["']"#).expect("valid regex");
    let mut urls = Vec::new();
    for cap in re.captures_iter(html) {
        let src = cap[1].trim();
        let resolved = if src.starts_with("http://") || src.starts_with("https://") {
            src.to_string()
        } else if src.starts_with("//") {
            format!("https:{src}")
        } else if src.starts_with('/') {
            format!("{}{}", base_url.trim_end_matches('/'), src)
        } else {
            format!("{}/{}", base_url.trim_end_matches('/'), src)
        };
        if !urls.contains(&resolved) {
            urls.push(resolved);
        }
    }
    urls
}

pub fn find_client_id_in_js(js: &str) -> Option<String> {
    // Matches client_id:"...", client_id:'...', or client_id=... in SoundCloud's webpack bundles.
    let re = Regex::new(r#"client_id\s*[:=]\s*["']([a-zA-Z0-9_-]{24,48})["']"#).ok()?;
    if let Some(cap) = re.captures(js) {
        return Some(cap[1].to_string());
    }
    let query_re = Regex::new(r#"client_id=([a-zA-Z0-9_-]{24,48})"#).ok()?;
    query_re.captures(js).map(|c| c[1].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_script_urls_and_client_id() {
        let html = r#"
            <html><head></head><body>
            <script crossorigin src="https://a-v2.sndcdn.com/assets/0-111.js"></script>
            <script src="/assets/app-222.js"></script>
            </body></html>
        "#;
        let urls = parse_script_urls(html, "https://soundcloud.com");
        assert_eq!(
            urls,
            vec![
                "https://a-v2.sndcdn.com/assets/0-111.js",
                "https://soundcloud.com/assets/app-222.js",
            ]
        );

        let js = r#"var e={base:"https://api-v2.soundcloud.com",client_id:"AbCdEfGhIjKlMnOpQrStUvWxYz012345"};"#;
        assert_eq!(
            find_client_id_in_js(js).as_deref(),
            Some("AbCdEfGhIjKlMnOpQrStUvWxYz012345")
        );
    }
}
