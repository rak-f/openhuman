//! Firecrawl web search and page fetch -- direct API (BYOK, not backend-proxied).
//!
//! **Scope**: Agent + CLI/RPC.
//!
//! **Endpoints**: `POST https://api.firecrawl.dev/v2/search`,
//! `POST https://api.firecrawl.dev/v2/scrape`,
//! `POST https://api.firecrawl.dev/v2/map`.
//!
//! **Auth**: `Authorization: Bearer <api key>`.
//!
//! When the user selects `firecrawl` as their search engine and has saved their
//! own Firecrawl API key, every call in this family goes straight from the
//! desktop client to `api.firecrawl.dev` -- the OpenHuman managed backend is
//! never involved. The managed (`engine = "managed"`) path is untouched by this
//! module.
//!
//! See <https://docs.firecrawl.dev> for the upstream API reference.

use crate::openhuman::tools::traits::{Tool, ToolCallOptions, ToolResult};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

const DEFAULT_API_URL: &str = "https://api.firecrawl.dev/v2";

/// Page metadata Firecrawl attaches to a scraped document. Search results carry
/// their URL and title at the top level *unless* the request asked for page
/// content, in which case they arrive here instead -- `FirecrawlDocument`
/// resolves across both spellings.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct FirecrawlMetadata {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, rename = "sourceURL")]
    pub source_url: Option<String>,
    #[serde(default, rename = "statusCode")]
    pub status_code: Option<u16>,
}

/// One Firecrawl document, shared by `/search`, `/scrape`, and `/map`.
///
/// The field set is the union of the three response shapes: `/search` web items
/// use `description`, news items use `snippet` + `date`, and `/scrape` returns
/// `markdown` with everything else under `metadata`.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct FirecrawlDocument {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub snippet: Option<String>,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub markdown: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub metadata: Option<FirecrawlMetadata>,
}

impl FirecrawlDocument {
    /// Top-level `url`, falling back to the scraped `metadata.sourceURL`. A
    /// document with neither is unusable and gets filtered out.
    fn resolved_url(&self) -> Option<String> {
        non_empty(self.url.as_deref()).or_else(|| {
            self.metadata
                .as_ref()
                .and_then(|m| non_empty(m.source_url.as_deref()))
        })
    }

    fn display_title(&self) -> String {
        non_empty(self.title.as_deref())
            .or_else(|| {
                self.metadata
                    .as_ref()
                    .and_then(|m| non_empty(m.title.as_deref()))
            })
            .unwrap_or_else(|| "Untitled".to_string())
    }

    /// Best available excerpt: the search description or news snippet, then a
    /// summary, then the scraped markdown body.
    fn excerpt(&self) -> Option<String> {
        non_empty(self.description.as_deref())
            .or_else(|| non_empty(self.snippet.as_deref()))
            .or_else(|| {
                self.metadata
                    .as_ref()
                    .and_then(|m| non_empty(m.description.as_deref()))
            })
            .or_else(|| non_empty(self.summary.as_deref()))
            .or_else(|| non_empty(self.markdown.as_deref()))
    }
}

/// `POST /v2/search` groups results by source rather than returning one flat
/// list, so each requested source is read out separately.
#[derive(Debug, Default, Deserialize, Serialize)]
pub struct FirecrawlSearchData {
    #[serde(default)]
    pub web: Vec<FirecrawlDocument>,
    #[serde(default)]
    pub news: Vec<FirecrawlDocument>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct FirecrawlSearchResponse {
    #[serde(default)]
    pub data: FirecrawlSearchData,
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Escape a remote page title for use as a markdown link label. Titles are
/// attacker-controlled, and an unescaped `[`/`]` breaks out of the link and
/// lets a crafted page inject markdown into the agent transcript.
fn escape_link_text(raw: &str) -> String {
    raw.replace('\\', r"\\")
        .replace('[', r"\[")
        .replace(']', r"\]")
}

/// Render a URL as a markdown link destination. Bare parentheses (common in
/// Wikipedia URLs) terminate the destination early, so wrap in angle brackets
/// and drop the characters that would close them.
fn escape_link_destination(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !matches!(c, '<' | '>' | ' '))
        .collect();
    format!("<{cleaned}>")
}

/// Shared HTTP plumbing for the Firecrawl BYOK tool family. Holds the user's key
/// and the direct `api.firecrawl.dev` base URL (overridable in tests).
#[derive(Clone)]
pub(crate) struct FirecrawlClient {
    api_key: Option<String>,
    api_url: String,
    max_results: usize,
    timeout_secs: u64,
}

impl FirecrawlClient {
    pub(crate) fn new(
        api_key: Option<String>,
        api_url: Option<String>,
        max_results: usize,
        timeout_secs: u64,
    ) -> Self {
        Self {
            api_key,
            api_url: api_url.unwrap_or_else(|| DEFAULT_API_URL.to_string()),
            max_results: max_results.clamp(1, 20),
            timeout_secs: timeout_secs.max(1),
        }
    }

    /// Build the HTTP client at call time, like `exa.rs::http_client`, so a
    /// TLS-backend failure surfaces as a tool error instead of aborting the
    /// process while a session is being constructed.
    fn http_client(&self) -> anyhow::Result<reqwest::Client> {
        crate::openhuman::util::tls::tls_client_builder()
            .timeout(Duration::from_secs(self.timeout_secs))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| anyhow::anyhow!("failed to build Firecrawl HTTP client: {e}"))
    }

    /// Destination host for the egress descriptor, e.g. `api.firecrawl.dev`.
    fn egress_host(&self) -> String {
        reqwest::Url::parse(&self.api_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_else(|| "api.firecrawl.dev".to_string())
    }

    /// Egress descriptor for a call to Firecrawl. The query (or the requested
    /// URL) is user content leaving the device, so it carries `Prompt` on top of
    /// the destination `Url` that `network_fetch` supplies.
    fn egress_descriptor(&self) -> crate::openhuman::security::egress::EgressDescriptor {
        crate::openhuman::security::egress::EgressDescriptor::network_fetch(self.egress_host())
            .with_data_kind(crate::openhuman::security::egress::DataKind::Prompt)
    }

    /// Privacy epic S7 (#4441): under `LocalOnly` the call is refused before
    /// anything reaches Firecrawl. Returns the `[policy-blocked]` tool result to
    /// hand straight back from `execute`, or `None` when the transfer is
    /// permitted.
    fn local_only_block(&self) -> Option<ToolResult> {
        crate::openhuman::security::egress::local_only_tool_block(&self.egress_descriptor())
            .map(ToolResult::error)
    }

    /// The configured key, or a user-actionable error naming exactly where to
    /// set it. Surfaced verbatim on the first search attempt.
    fn key(&self) -> anyhow::Result<&str> {
        self.api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Firecrawl search unavailable: no API key configured. Add your Firecrawl \
                     API key under Connections > Search engine, set FIRECRAWL_API_KEY or \
                     OPENHUMAN_FIRECRAWL_API_KEY, or add search.firecrawl.api_key to config.toml."
                )
            })
    }

    /// Requested result count. An explicit per-call value is clamped to 1..=20
    /// rather than to the configured `max_results` -- config supplies the
    /// *default* when the call omits one, and a caller may ask for more (this
    /// matches `exa.rs`).
    fn requested_results(&self, args: &Value) -> usize {
        args.get("max_results")
            .or_else(|| args.get("limit"))
            .and_then(Value::as_u64)
            .map(|n| n.clamp(1, 20) as usize)
            .unwrap_or(self.max_results)
    }

    async fn post(&self, path: &str, body: Value) -> anyhow::Result<Value> {
        let api_key = self.key()?;
        let client = self.http_client()?;
        let url = format!("{}/{}", self.api_url.trim_end_matches('/'), path);
        tracing::debug!(
            path,
            timeout_secs = self.timeout_secs,
            "[firecrawl] POST {url} (direct BYOK)"
        );

        // Egress spine (privacy epic S2, #4436): disclose the destination before
        // contacting Firecrawl. `local_only_block` has already refused the call
        // if the live policy forbids it.
        crate::openhuman::security::egress::emit_external_transfer(self.egress_descriptor());

        let resp = client
            .post(&url)
            .bearer_auth(api_key)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                tracing::warn!("[firecrawl] request to {path} failed: {e}");
                anyhow::anyhow!("Firecrawl request failed: {e}")
            })?;

        let status = resp.status();
        if !status.is_success() {
            // Read and drop the body: Firecrawl echoes the request back in
            // errors and the message reaches the agent transcript.
            let body_len = resp.text().await.unwrap_or_default().len();
            tracing::warn!(status = %status, body_len, "[firecrawl] non-2xx response");
            if status == reqwest::StatusCode::UNAUTHORIZED
                || status == reqwest::StatusCode::FORBIDDEN
            {
                anyhow::bail!(
                    "Firecrawl rejected the configured API key (HTTP {status}). \
                     Check your Firecrawl API key under Connections > Search engine."
                );
            }
            if status == reqwest::StatusCode::PAYMENT_REQUIRED {
                anyhow::bail!(
                    "Firecrawl returned HTTP {status}: the account is out of credits. \
                     Check your plan at https://firecrawl.dev."
                );
            }
            anyhow::bail!("Firecrawl returned non-2xx status {status}");
        }

        resp.json().await.map_err(|e| {
            tracing::warn!("[firecrawl] failed to read response JSON: {e}");
            anyhow::anyhow!("Failed to read Firecrawl response JSON: {e}")
        })
    }

    fn render_plain(&self, results: &[FirecrawlDocument], heading: &str, limit: usize) -> String {
        if results.is_empty() {
            return format!("No Firecrawl results for: {heading}");
        }

        let mut lines = vec![format!("Search results for: {heading} (via Firecrawl)")];
        for (i, item) in results.iter().take(limit).enumerate() {
            lines.push(format!("{}. {}", i + 1, item.display_title()));
            if let Some(url) = item.resolved_url() {
                lines.push(format!("   {url}"));
            }
            if let Some(date) = non_empty(item.date.as_deref()) {
                lines.push(format!("   Published: {date}"));
            }
            if let Some(excerpt) = item.excerpt() {
                let truncated = crate::openhuman::util::truncate_with_ellipsis(&excerpt, 500);
                lines.push(format!("   {truncated}"));
            }
        }
        lines.join("\n")
    }

    fn render_markdown(&self, results: &[FirecrawlDocument], heading: &str, limit: usize) -> String {
        if results.is_empty() {
            return format!("_No Firecrawl results for `{heading}`._");
        }

        let mut out = format!("# Firecrawl results -- `{heading}`\n");
        for item in results.iter().take(limit) {
            match item.resolved_url() {
                Some(url) => out.push_str(&format!(
                    "\n## [{}]({})\n",
                    escape_link_text(&item.display_title()),
                    escape_link_destination(&url)
                )),
                None => out.push_str(&format!(
                    "\n## {}\n",
                    escape_link_text(&item.display_title())
                )),
            }
            if let Some(date) = non_empty(item.date.as_deref()) {
                out.push_str(&format!("_Published: {date}_\n\n"));
            }
            if let Some(excerpt) = item.excerpt() {
                let truncated = crate::openhuman::util::truncate_with_suffix(&excerpt, 500, "...");
                out.push_str(&format!("> {truncated}\n"));
            }
        }
        out
    }

    /// `limit` caps how many documents are rendered. Search passes the requested
    /// result count; `firecrawl_scrape` passes 1 and `firecrawl_map` the
    /// discovered link count, so neither is silently trimmed to `max_results`.
    fn to_result(
        &self,
        results: &[FirecrawlDocument],
        heading: &str,
        limit: usize,
        options: &ToolCallOptions,
    ) -> ToolResult {
        let mut result = ToolResult::success(self.render_plain(results, heading, limit));
        if options.prefer_markdown {
            result.markdown_formatted = Some(self.render_markdown(results, heading, limit));
        }
        result
    }
}

/// Web / news search via the Firecrawl API (`POST /v2/search`).
pub struct FirecrawlSearchTool {
    tool_name: &'static str,
    client: FirecrawlClient,
}

impl FirecrawlSearchTool {
    pub fn new(
        api_key: Option<String>,
        api_url: Option<String>,
        max_results: usize,
        timeout_secs: u64,
    ) -> Self {
        Self {
            tool_name: "firecrawl_search",
            client: FirecrawlClient::new(api_key, api_url, max_results, timeout_secs),
        }
    }

    /// Same tool under the canonical `web_search_tool` slot, so selecting
    /// Firecrawl satisfies the agent's generic "search the web" affordance.
    pub fn new_web_search_tool(
        api_key: Option<String>,
        api_url: Option<String>,
        max_results: usize,
        timeout_secs: u64,
    ) -> Self {
        Self {
            tool_name: "web_search_tool",
            client: FirecrawlClient::new(api_key, api_url, max_results, timeout_secs),
        }
    }

    /// Requested sources, restricted to the two text-bearing ones. Firecrawl
    /// also serves an `images` source, but its items carry base64 data URLs that
    /// would flood the agent transcript, so it is deliberately not offered.
    fn requested_sources(args: &Value) -> Vec<String> {
        let requested = args
            .get("sources")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| non_empty(v.as_str()))
                    .map(|s| s.to_ascii_lowercase())
                    .filter(|s| s == "web" || s == "news")
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if requested.is_empty() {
            vec!["web".to_string()]
        } else {
            requested
        }
    }

    fn build_body(&self, args: &Value, query: &str) -> Value {
        let mut body = json!({
            "query": query,
            "limit": self.client.requested_results(args),
            "sources": Self::requested_sources(args),
        });
        if let Some(location) = non_empty(args.get("location").and_then(Value::as_str)) {
            body["location"] = json!(location);
        }
        if let Some(tbs) = non_empty(args.get("time_range").and_then(Value::as_str)) {
            body["tbs"] = json!(tbs);
        }
        // Opt-in page content. Firecrawl only scrapes result pages when asked,
        // so this stays off by default to keep searches fast and cheap.
        if args
            .get("include_content")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            body["scrapeOptions"] = json!({ "formats": ["markdown"] });
        }
        body
    }
}

#[async_trait]
impl Tool for FirecrawlSearchTool {
    fn name(&self) -> &str {
        self.tool_name
    }

    fn description(&self) -> &str {
        "Search the web with Firecrawl. Returns ranked pages with URLs, titles, and snippets, \
         optionally including the full page content as markdown. Supports web and news sources, \
         a geographic location, and a time-range filter."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "The search query."
                },
                "max_results": {
                    "type": "integer",
                    "description": "Maximum number of results to return (default from config, max 20)."
                },
                "sources": {
                    "type": "array",
                    "items": { "type": "string", "enum": ["web", "news"] },
                    "description": "Which result sources to search. Defaults to ['web']."
                },
                "location": {
                    "type": "string",
                    "description": "Bias results to a location, e.g. 'Germany' or 'San Francisco, California'."
                },
                "time_range": {
                    "type": "string",
                    "description": "Restrict to recent results using Firecrawl's tbs syntax, e.g. 'qdr:d' (day), 'qdr:w' (week), 'qdr:m' (month), 'qdr:y' (year)."
                },
                "include_content": {
                    "type": "boolean",
                    "description": "Also scrape and return each result page as markdown (slower, costs more credits)."
                }
            },
            "required": ["query"]
        })
    }

    fn supports_markdown(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        self.execute_with_options(args, ToolCallOptions::default())
            .await
    }

    async fn execute_with_options(
        &self,
        args: Value,
        options: ToolCallOptions,
    ) -> anyhow::Result<ToolResult> {
        if let Some(blocked) = self.client.local_only_block() {
            return Ok(blocked);
        }

        let query = non_empty(args.get("query").and_then(Value::as_str))
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: query"))?;

        let limit = self.client.requested_results(&args);
        let body = self.build_body(&args, &query);
        let value = self.client.post("search", body).await?;
        let parsed: FirecrawlSearchResponse = serde_json::from_value(value).map_err(|e| {
            tracing::warn!("[firecrawl] failed to parse search response: {e}");
            anyhow::anyhow!("Failed to parse Firecrawl response: {e}")
        })?;

        // Web first, then news, so the ordering the agent sees matches the
        // order the sources were documented in.
        let mut results = parsed.data.web;
        results.extend(parsed.data.news);
        results.retain(|doc| doc.resolved_url().is_some());
        tracing::debug!(result_count = results.len(), "[firecrawl] search ok");

        Ok(self.client.to_result(&results, &query, limit, &options))
    }
}

/// Fetch one page as clean markdown via the Firecrawl API (`POST /v2/scrape`).
pub struct FirecrawlScrapeTool {
    client: FirecrawlClient,
}

impl FirecrawlScrapeTool {
    pub fn new(
        api_key: Option<String>,
        api_url: Option<String>,
        max_results: usize,
        timeout_secs: u64,
    ) -> Self {
        Self {
            client: FirecrawlClient::new(api_key, api_url, max_results, timeout_secs),
        }
    }
}

#[async_trait]
impl Tool for FirecrawlScrapeTool {
    fn name(&self) -> &str {
        "firecrawl_scrape"
    }

    fn description(&self) -> &str {
        "Fetch a single web page through Firecrawl and return it as clean, LLM-ready markdown. \
         Handles JavaScript rendering and anti-bot measures, so use it for pages a plain HTTP \
         fetch cannot read."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "The page URL to fetch."
                },
                "only_main_content": {
                    "type": "boolean",
                    "description": "Strip navigation, headers, and footers (default true). Set false when a nav-heavy page comes back near-empty."
                },
                "wait_for": {
                    "type": "integer",
                    "description": "Milliseconds to wait for client-side rendering before capturing the page."
                }
            },
            "required": ["url"]
        })
    }

    fn supports_markdown(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        self.execute_with_options(args, ToolCallOptions::default())
            .await
    }

    async fn execute_with_options(
        &self,
        args: Value,
        options: ToolCallOptions,
    ) -> anyhow::Result<ToolResult> {
        if let Some(blocked) = self.client.local_only_block() {
            return Ok(blocked);
        }

        let url = non_empty(args.get("url").and_then(Value::as_str))
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: url"))?;

        let mut body = json!({
            "url": url,
            "formats": ["markdown"],
        });
        if let Some(only_main) = args.get("only_main_content").and_then(Value::as_bool) {
            body["onlyMainContent"] = json!(only_main);
        }
        if let Some(wait_for) = args.get("wait_for").and_then(Value::as_u64) {
            body["waitFor"] = json!(wait_for);
        }

        let value = self.client.post("scrape", body).await?;
        let document: FirecrawlDocument =
            serde_json::from_value(value.get("data").cloned().unwrap_or_else(|| json!({})))
                .map_err(|e| {
                    tracing::warn!("[firecrawl] failed to parse scrape response: {e}");
                    anyhow::anyhow!("Failed to parse Firecrawl response: {e}")
                })?;

        // The scraped body is the whole point of this tool, so render the
        // markdown in full rather than through the shared excerpt truncation.
        let Some(markdown) = non_empty(document.markdown.as_deref()) else {
            return Ok(self.client.to_result(&[document], &url, 1, &options));
        };

        let heading = document.display_title();
        let mut result = ToolResult::success(format!("{heading}\n{url}\n\n{markdown}"));
        if options.prefer_markdown {
            result.markdown_formatted = Some(format!(
                "# [{}]({})\n\n{markdown}",
                escape_link_text(&heading),
                escape_link_destination(&url)
            ));
        }
        Ok(result)
    }
}

/// Discover the URLs on a site without fetching their content
/// (`POST /v2/map`).
pub struct FirecrawlMapTool {
    client: FirecrawlClient,
}

impl FirecrawlMapTool {
    pub fn new(
        api_key: Option<String>,
        api_url: Option<String>,
        max_results: usize,
        timeout_secs: u64,
    ) -> Self {
        Self {
            client: FirecrawlClient::new(api_key, api_url, max_results, timeout_secs),
        }
    }
}

#[async_trait]
impl Tool for FirecrawlMapTool {
    fn name(&self) -> &str {
        "firecrawl_map"
    }

    fn description(&self) -> &str {
        "List the URLs on a website using Firecrawl, without fetching their content. Use it to \
         understand a site's structure or locate the right page before calling firecrawl_scrape."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "The site URL to map, e.g. 'https://docs.example.com'."
                },
                "search": {
                    "type": "string",
                    "description": "Only return URLs matching this term."
                },
                "max_results": {
                    "type": "integer",
                    "description": "Maximum number of URLs to return (default from config, max 20)."
                }
            },
            "required": ["url"]
        })
    }

    fn supports_markdown(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        self.execute_with_options(args, ToolCallOptions::default())
            .await
    }

    async fn execute_with_options(
        &self,
        args: Value,
        options: ToolCallOptions,
    ) -> anyhow::Result<ToolResult> {
        if let Some(blocked) = self.client.local_only_block() {
            return Ok(blocked);
        }

        let url = non_empty(args.get("url").and_then(Value::as_str))
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: url"))?;

        let limit = self.client.requested_results(&args);
        let mut body = json!({
            "url": url,
            "limit": limit,
        });
        if let Some(search) = non_empty(args.get("search").and_then(Value::as_str)) {
            body["search"] = json!(search);
        }

        // `/map` returns its documents under a top-level `links` array, not the
        // `data` envelope the other two endpoints use.
        let value = self.client.post("map", body).await?;
        let mut links: Vec<FirecrawlDocument> =
            serde_json::from_value(value.get("links").cloned().unwrap_or_else(|| json!([])))
                .map_err(|e| {
                    tracing::warn!("[firecrawl] failed to parse map response: {e}");
                    anyhow::anyhow!("Failed to parse Firecrawl response: {e}")
                })?;
        links.retain(|doc| doc.resolved_url().is_some());
        tracing::debug!(link_count = links.len(), "[firecrawl] map ok");

        let count = links.len();
        Ok(self
            .client
            .to_result(&links, &format!("URLs on {url}"), count, &options))
    }
}

#[cfg(test)]
#[path = "firecrawl_tests.rs"]
mod tests;
