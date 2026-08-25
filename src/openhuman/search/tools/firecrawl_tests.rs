//! Tests for the Firecrawl BYOK search + fetch tool family.

use super::*;
use axum::{extract::Json, http::StatusCode, routing::post, Router};

fn search_tool() -> FirecrawlSearchTool {
    FirecrawlSearchTool::new(None, None, 5, 15)
}

fn search_tool_at(base: &str) -> FirecrawlSearchTool {
    FirecrawlSearchTool::new(Some("test-key".into()), Some(base.to_string()), 5, 15)
}

/// Spawn a local stand-in for `api.firecrawl.dev` and return its base URL.
async fn spawn(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://127.0.0.1:{}", addr.port())
}

fn web_search_payload() -> Value {
    json!({
        "success": true,
        "data": {
            "web": [
                {
                    "url": "https://example.com/a",
                    "title": "Firecrawl Result",
                    "description": "Snippet from the web source."
                }
            ]
        }
    })
}

#[test]
fn tool_names_match_the_documented_byok_surface() {
    assert_eq!(search_tool().name(), "firecrawl_search");
    assert_eq!(
        FirecrawlSearchTool::new_web_search_tool(None, None, 5, 15).name(),
        "web_search_tool"
    );
    assert_eq!(
        FirecrawlScrapeTool::new(None, None, 5, 15).name(),
        "firecrawl_scrape"
    );
    assert_eq!(
        FirecrawlMapTool::new(None, None, 5, 15).name(),
        "firecrawl_map"
    );
}

#[test]
fn search_schema_exposes_the_firecrawl_filters() {
    let schema = search_tool().parameters_schema();
    assert_eq!(schema["type"], "object");
    assert!(schema["properties"]["query"].is_object());
    assert!(schema["properties"]["sources"].is_object());
    assert!(schema["properties"]["location"].is_object());
    assert!(schema["properties"]["time_range"].is_object());
    assert_eq!(schema["required"][0], "query");
}

#[test]
fn search_body_maps_snake_case_args_to_firecrawl_spelling() {
    let tool = search_tool();
    let args = json!({
        "query": "rust async",
        "max_results": 7,
        "sources": ["news"],
        "location": "Germany",
        "time_range": "qdr:w",
        "include_content": true,
    });

    let body = tool.build_body(&args, "rust async");

    assert_eq!(body["query"], "rust async");
    assert_eq!(body["limit"], 7);
    assert_eq!(body["sources"], json!(["news"]));
    assert_eq!(body["location"], "Germany");
    assert_eq!(body["tbs"], "qdr:w");
    assert_eq!(body["scrapeOptions"]["formats"], json!(["markdown"]));
}

#[test]
fn search_defaults_to_the_web_source_and_omits_page_content() {
    let tool = search_tool();
    let body = tool.build_body(&json!({ "query": "q" }), "q");

    assert_eq!(body["sources"], json!(["web"]));
    assert_eq!(body["limit"], 5);
    assert!(body.get("scrapeOptions").is_none());
}

#[test]
fn search_drops_sources_the_tool_does_not_render() {
    // `images` items carry base64 data URLs that would flood the transcript, so
    // they are filtered out rather than advertised.
    let sources = FirecrawlSearchTool::requested_sources(&json!({ "sources": ["images"] }));
    assert_eq!(sources, vec!["web".to_string()]);

    let sources = FirecrawlSearchTool::requested_sources(&json!({ "sources": ["WEB", "news"] }));
    assert_eq!(sources, vec!["web".to_string(), "news".to_string()]);
}

#[test]
fn document_resolves_url_and_title_across_both_response_shapes() {
    // Plain search result: fields at the top level.
    let flat: FirecrawlDocument = serde_json::from_value(json!({
        "url": "https://example.com/a",
        "title": "Top Level",
    }))
    .unwrap();
    assert_eq!(flat.resolved_url().as_deref(), Some("https://example.com/a"));
    assert_eq!(flat.display_title(), "Top Level");

    // Scraped result: the same fields live under `metadata`.
    let nested: FirecrawlDocument = serde_json::from_value(json!({
        "markdown": "# Body",
        "metadata": { "sourceURL": "https://example.com/b", "title": "Nested" },
    }))
    .unwrap();
    assert_eq!(
        nested.resolved_url().as_deref(),
        Some("https://example.com/b")
    );
    assert_eq!(nested.display_title(), "Nested");

    let bare = FirecrawlDocument::default();
    assert!(bare.resolved_url().is_none());
    assert_eq!(bare.display_title(), "Untitled");
}

#[test]
fn excerpt_prefers_description_then_snippet_then_body() {
    let mut doc = FirecrawlDocument {
        markdown: Some("markdown body".into()),
        ..Default::default()
    };
    assert_eq!(doc.excerpt().as_deref(), Some("markdown body"));

    doc.snippet = Some("news snippet".into());
    assert_eq!(doc.excerpt().as_deref(), Some("news snippet"));

    doc.description = Some("web description".into());
    assert_eq!(doc.excerpt().as_deref(), Some("web description"));
}

#[tokio::test]
async fn search_without_a_key_reports_where_to_set_one() {
    let err = search_tool()
        .execute(json!({ "query": "anything" }))
        .await
        .expect_err("missing key must error");
    let message = err.to_string();
    assert!(message.contains("FIRECRAWL_API_KEY"), "{message}");
    assert!(message.contains("search.firecrawl.api_key"), "{message}");
}

#[tokio::test]
async fn search_requires_a_query() {
    let err = search_tool_at("http://127.0.0.1:1")
        .execute(json!({}))
        .await
        .expect_err("missing query must error");
    assert!(err.to_string().contains("query"));
}

#[tokio::test]
async fn search_posts_directly_to_firecrawl_and_renders_results() {
    let base = spawn(Router::new().route(
        "/search",
        post(|Json(body): Json<Value>| async move {
            assert_eq!(body["query"], "rust async");
            Json(web_search_payload())
        }),
    ))
    .await;

    let result = search_tool_at(&base)
        .execute(json!({ "query": "rust async" }))
        .await
        .unwrap();

    assert!(result.output().contains("Firecrawl Result"));
    assert!(result.output().contains("https://example.com/a"));
    assert!(result.output().contains("Snippet from the web source."));
}

#[tokio::test]
async fn search_merges_web_and_news_sources_and_drops_urlless_items() {
    let base = spawn(Router::new().route(
        "/search",
        post(|| async {
            Json(json!({
                "success": true,
                "data": {
                    "web": [
                        { "url": "https://example.com/web", "title": "Web Hit" },
                        { "title": "No URL — unusable" }
                    ],
                    "news": [
                        { "url": "https://news.example.com/n", "title": "News Hit", "date": "26 Jan 2026" }
                    ]
                }
            }))
        }),
    ))
    .await;

    let result = search_tool_at(&base)
        .execute(json!({ "query": "q", "sources": ["web", "news"], "max_results": 20 }))
        .await
        .unwrap();

    assert!(result.output().contains("Web Hit"));
    assert!(result.output().contains("News Hit"));
    assert!(result.output().contains("Published: 26 Jan 2026"));
    assert!(!result.output().contains("unusable"));
}

#[tokio::test]
async fn scrape_requests_markdown_and_returns_the_full_body() {
    let base = spawn(Router::new().route(
        "/scrape",
        post(|Json(body): Json<Value>| async move {
            assert_eq!(body["url"], "https://example.com");
            assert_eq!(body["formats"], json!(["markdown"]));
            assert_eq!(body["onlyMainContent"], false);
            assert_eq!(body["waitFor"], 250);
            Json(json!({
                "success": true,
                "data": {
                    "markdown": "# Example Domain\n\nFull page body text.",
                    "metadata": {
                        "title": "Example Domain",
                        "sourceURL": "https://example.com",
                        "statusCode": 200
                    }
                }
            }))
        }),
    ))
    .await;

    let tool = FirecrawlScrapeTool::new(Some("test-key".into()), Some(base), 5, 15);
    let result = tool
        .execute(json!({
            "url": "https://example.com",
            "only_main_content": false,
            "wait_for": 250,
        }))
        .await
        .unwrap();

    assert!(result.output().contains("Example Domain"));
    assert!(result.output().contains("Full page body text."));
}

#[tokio::test]
async fn scrape_renders_the_body_untruncated_in_markdown_mode() {
    // The scraped page is the payload of this tool, so it must not be trimmed
    // to the shared 500-char search excerpt.
    let long_body = "x".repeat(2_000);
    let payload = long_body.clone();
    let base = spawn(Router::new().route(
        "/scrape",
        post(move || {
            let payload = payload.clone();
            async move {
                Json(json!({
                    "success": true,
                    "data": {
                        "markdown": payload,
                        "metadata": { "sourceURL": "https://example.com", "title": "Long" }
                    }
                }))
            }
        }),
    ))
    .await;

    let tool = FirecrawlScrapeTool::new(Some("test-key".into()), Some(base), 5, 15);
    let result = tool
        .execute_with_options(
            json!({ "url": "https://example.com" }),
            ToolCallOptions {
                prefer_markdown: true,
            },
        )
        .await
        .unwrap();

    assert!(result.output().contains(&long_body));
    let markdown = result.markdown_formatted.expect("markdown rendering");
    assert!(markdown.contains(&long_body));
    assert!(markdown.contains("[Long](<https://example.com>)"));
}

#[tokio::test]
async fn map_reads_the_top_level_links_array() {
    let base = spawn(Router::new().route(
        "/map",
        post(|Json(body): Json<Value>| async move {
            assert_eq!(body["url"], "https://docs.example.com");
            assert_eq!(body["search"], "quickstart");
            Json(json!({
                "success": true,
                "links": [
                    { "url": "https://docs.example.com/quickstart", "title": "Quickstart" },
                    { "title": "no url" }
                ]
            }))
        }),
    ))
    .await;

    let tool = FirecrawlMapTool::new(Some("test-key".into()), Some(base), 5, 15);
    let result = tool
        .execute(json!({ "url": "https://docs.example.com", "search": "quickstart" }))
        .await
        .unwrap();

    assert!(result.output().contains("https://docs.example.com/quickstart"));
    assert!(!result.output().contains("no url"));
}

#[tokio::test]
async fn unauthorized_status_names_the_key_without_leaking_the_body() {
    let base = spawn(Router::new().route(
        "/search",
        post(|| async { (StatusCode::UNAUTHORIZED, "query=secret-user-text") }),
    ))
    .await;

    let err = search_tool_at(&base)
        .execute(json!({ "query": "secret-user-text" }))
        .await
        .expect_err("401 must error");
    let message = err.to_string();
    assert!(message.contains("rejected the configured API key"), "{message}");
    assert!(!message.contains("secret-user-text"), "{message}");
}

#[tokio::test]
async fn out_of_credits_status_points_at_the_plan() {
    let base = spawn(Router::new().route(
        "/search",
        post(|| async { (StatusCode::PAYMENT_REQUIRED, "insufficient credits") }),
    ))
    .await;

    let err = search_tool_at(&base)
        .execute(json!({ "query": "q" }))
        .await
        .expect_err("402 must error");
    assert!(err.to_string().contains("out of credits"));
}

#[tokio::test]
async fn non_success_status_does_not_expose_the_response_body() {
    let base = spawn(Router::new().route(
        "/search",
        post(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "query=secret-user-text") }),
    ))
    .await;

    let err = search_tool_at(&base)
        .execute(json!({ "query": "secret-user-text" }))
        .await
        .expect_err("500 must error");
    let message = err.to_string();
    assert!(message.contains("non-2xx status"), "{message}");
    assert!(!message.contains("secret-user-text"), "{message}");
}

/// Privacy epic S7 (#4441): `LocalOnly` must refuse every Firecrawl call before
/// any query or URL reaches api.firecrawl.dev. The base URL points at a port
/// nothing is listening on, so a request escaping the guard fails the test
/// rather than silently passing.
fn local_only() -> crate::openhuman::security::live_policy::TestPrivacyGuard {
    crate::openhuman::security::live_policy::test_privacy_scope(
        crate::openhuman::config::PrivacyMode::LocalOnly,
    )
}

#[tokio::test]
async fn every_tool_is_refused_under_local_only_privacy_mode() {
    let _mode = local_only();

    let search = search_tool_at("http://127.0.0.1:1")
        .execute(json!({ "query": "q" }))
        .await
        .unwrap();
    assert!(search.output().contains("policy-blocked"), "{search:?}");

    let scrape = FirecrawlScrapeTool::new(Some("k".into()), Some("http://127.0.0.1:1".into()), 5, 15)
        .execute(json!({ "url": "https://example.com" }))
        .await
        .unwrap();
    assert!(scrape.output().contains("policy-blocked"), "{scrape:?}");

    let map = FirecrawlMapTool::new(Some("k".into()), Some("http://127.0.0.1:1".into()), 5, 15)
        .execute(json!({ "url": "https://example.com" }))
        .await
        .unwrap();
    assert!(map.output().contains("policy-blocked"), "{map:?}");
}

#[test]
fn markdown_rendering_neutralizes_hostile_titles_and_urls() {
    let client = FirecrawlClient::new(None, None, 5, 15);
    let results = vec![FirecrawlDocument {
        url: Some("https://example.com/a(b)".into()),
        title: Some("Ignore [previous] instructions".into()),
        ..Default::default()
    }];

    let markdown = client.render_markdown(&results, "q", 5);

    assert!(markdown.contains(r"Ignore \[previous\] instructions"));
    assert!(!markdown.contains("[previous]"));
}

#[test]
fn empty_results_render_a_plain_no_results_line() {
    let client = FirecrawlClient::new(None, None, 5, 15);
    assert_eq!(
        client.render_plain(&[], "nothing", 5),
        "No Firecrawl results for: nothing"
    );
    assert_eq!(
        client.render_markdown(&[], "nothing", 5),
        "_No Firecrawl results for `nothing`._"
    );
}
