// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use super::emoji::EmojiUploadEndpoint;
use super::error::http_error;
use super::models::{AboutResponse, SiteResponse};
use super::rate_limit::{RETRY_BUFFER, parse_rate_limit_wait, summarize_rate_limit_body};
use crate::config::DiscourseConfig;
use crate::utils::normalize_baseurl;
use anyhow::{Context, Result, anyhow};
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::{StatusCode, Url, redirect};
use serde::de::DeserializeOwned;
use std::collections::HashSet;
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MAX_RATE_LIMIT_RETRIES: u32 = 5;

/// Cap on a response body buffered into memory.
///
/// Every JSON endpoint `dsc` calls is far below this; the largest routine
/// payloads are the site-settings catalogue and a full topic page. Backup
/// archives and Data Explorer CSV are streamed to disk instead and are not
/// subject to this cap. Without it, a hostile or malfunctioning host can
/// stream an unbounded body and drive memory use until the request timeout.
const MAX_BODY_BYTES: u64 = 64 * 1024 * 1024;

/// Cap on redirect hops within the forum's own host.
const MAX_REDIRECTS: usize = 5;

/// Cap on pages followed for a "list everything" pagination loop (category
/// topics, deleted topics, private messages, group fallback listing).
///
/// Cycle detection alone only rejects an exact repeated continuation path; a
/// server that returns indefinitely many unique paths would otherwise page
/// forever. Matches the cap already used independently by the Data Explorer
/// and webhook pagination loops.
pub(super) const MAX_PAGINATION_PAGES: usize = 1_000;

/// Cap on connection establishment; a dead/unreachable host should fail fast
/// rather than hang the CLI indefinitely.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Cap on total request time, generous enough for the largest routine
/// payloads (theme bundle/emoji uploads, full setting/topic pulls).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone)]
pub struct VersionInfo {
    pub version: Option<String>,
    pub commit: Option<String>,
}

/// HTTP client for the Discourse API.
#[derive(Clone)]
pub struct DiscourseClient {
    baseurl: String,
    client: Client,
    /// Last successful emoji-upload endpoint, shared by client clones.
    pub(crate) emoji_upload_endpoint: Arc<Mutex<Option<EmojiUploadEndpoint>>>,
}

impl DiscourseClient {
    /// Create a new Discourse API client.
    pub fn new(config: &DiscourseConfig) -> Result<Self> {
        let baseurl = normalize_baseurl(&config.baseurl);
        if baseurl.is_empty() {
            return Err(anyhow!(
                "missing baseurl for discourse {}; please set baseurl or check your config",
                config.name
            ));
        }

        let mut headers = HeaderMap::new();
        if let (Some(apikey), Some(api_username)) =
            (config.apikey.as_ref(), config.api_username.as_ref())
        {
            headers.insert(
                "Api-Key",
                HeaderValue::from_str(apikey).context("invalid api key")?,
            );
            headers.insert(
                "Api-Username",
                HeaderValue::from_str(api_username).context("invalid api username")?,
            );
        }

        let client = Client::builder()
            .default_headers(headers)
            .redirect(same_origin_redirect_policy(&baseurl))
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .context("building http client")?;

        Ok(Self {
            baseurl,
            client,
            emoji_upload_endpoint: Arc::new(Mutex::new(None)),
        })
    }

    /// Return the configured base URL.
    pub fn baseurl(&self) -> &str {
        &self.baseurl
    }

    /// Return the underlying reqwest client, for requests that need to
    /// opt out of the standard per-request timeout (e.g. bulk backup
    /// downloads that can legitimately take minutes).
    pub(crate) fn raw_client(&self) -> &Client {
        &self.client
    }

    pub(crate) fn get(&self, path: &str) -> Result<Response> {
        let url = format!("{}{}", self.baseurl, path);
        // Route GETs through `send_retrying` so a 429 response (whether
        // from Discourse's app-level rate limit or a fronting nginx)
        // is retried automatically. Crucial for the analytics command
        // which can fan out tens of GETs back-to-back.
        self.send_retrying(|| Ok(self.client.get(&url).timeout(REQUEST_TIMEOUT)))
    }

    /// GET a path that only responds to an XHR request (some admin config
    /// controllers, e.g. Upcoming Changes, reject a plain browser/API GET).
    pub(crate) fn get_xhr(&self, path: &str) -> Result<Response> {
        let url = format!("{}{}", self.baseurl, path);
        self.send_retrying(|| {
            Ok(self
                .client
                .get(&url)
                .header("X-Requested-With", "XMLHttpRequest")
                .timeout(REQUEST_TIMEOUT))
        })
    }

    pub(crate) fn post(&self, path: &str) -> Result<reqwest::blocking::RequestBuilder> {
        let url = format!("{}{}", self.baseurl, path);
        Ok(self.client.post(url).timeout(REQUEST_TIMEOUT))
    }

    pub(crate) fn put(&self, path: &str) -> Result<reqwest::blocking::RequestBuilder> {
        let url = format!("{}{}", self.baseurl, path);
        Ok(self.client.put(url).timeout(REQUEST_TIMEOUT))
    }

    pub(crate) fn delete_builder(&self, path: &str) -> Result<RequestBuilder> {
        let url = format!("{}{}", self.baseurl, path);
        Ok(self.client.delete(url).timeout(REQUEST_TIMEOUT))
    }

    /// Send a request, retrying up to 5 times on HTTP 429 responses.
    ///
    /// The `build` closure is called once per attempt and must produce a fresh
    /// `RequestBuilder` each time; this lets callers with non-cloneable bodies
    /// (e.g. multipart forms) participate in retries.
    pub(crate) fn send_retrying<F>(&self, mut build: F) -> Result<Response>
    where
        F: FnMut() -> Result<RequestBuilder>,
    {
        let mut attempt: u32 = 0;
        loop {
            let rb = build()?;
            let response = rb.send().context("sending request")?;
            if response.status() != StatusCode::TOO_MANY_REQUESTS {
                return Ok(response);
            }
            let headers = response.headers().clone();
            let body = response
                .text_capped()
                .unwrap_or_else(|_| "<failed to read 429 body>".to_string());
            if attempt >= MAX_RATE_LIMIT_RETRIES {
                return Err(anyhow!(
                    "rate-limited after {} retries: {}",
                    MAX_RATE_LIMIT_RETRIES,
                    summarize_rate_limit_body(&body)
                ));
            }
            attempt += 1;
            let wait = parse_rate_limit_wait(&headers, &body) + RETRY_BUFFER;
            eprintln!(
                "Rate limited, waiting {}s (retry {}/{})",
                wait.as_secs(),
                attempt,
                MAX_RATE_LIMIT_RETRIES
            );
            std::thread::sleep(wait);
        }
    }

    /// Fetch the Discourse site title.
    pub fn fetch_site_title(&self) -> Result<String> {
        let site_json_error = match self.get("/site.json") {
            Ok(response) => {
                let status = response.status();
                let text = response
                    .text_capped()
                    .context("reading site.json response body")?;
                if status.is_success() {
                    let body: SiteResponse =
                        serde_json::from_str(&text).context("parsing site.json")?;
                    return Ok(body.site.title);
                }
                anyhow!("site.json request failed with {}", status)
            }
            Err(err) => err,
        };

        let response = self.get("/")?;
        let status = response.status();
        let html = response.text_capped().context("reading site HTML")?;
        if !status.is_success() {
            return Err(anyhow!(
                "site title lookup failed (site.json error: {}; HTML request failed with {})",
                site_json_error,
                status
            ));
        }
        if let Some(title) = extract_html_title(&html) {
            return Ok(title);
        }
        Err(anyhow!(
            "site title lookup failed (site.json error: {}; HTML missing <title>)",
            site_json_error
        ))
    }

    /// Fetch the current Discourse version and commit hash.
    pub fn fetch_version_info(&self) -> Result<VersionInfo> {
        let mut version = None;
        let mut commit = None;
        let mut last_err = None;

        match self.get("/about.json") {
            Ok(response) => {
                let status = response.status();
                if !status.is_success() {
                    last_err = Some(anyhow!("about.json request failed with {}", status));
                } else {
                    match response.json::<AboutResponse>() {
                        Ok(body) => {
                            version = body.about.version.or(body.about.installed_version);
                        }
                        Err(err) => {
                            last_err = Some(anyhow!("reading about.json: {}", err));
                        }
                    }
                }
            }
            Err(err) => {
                last_err = Some(err);
            }
        }

        match self.get("/") {
            Ok(response) => {
                let status = response.status();
                let html = response.text_capped().context("reading site HTML")?;
                if !status.is_success() {
                    last_err = Some(anyhow!("site HTML request failed with {}", status));
                } else if let Some(content) = extract_meta_content(&html, "generator") {
                    let (html_version, html_commit) = parse_generator_content(&content);
                    if version.is_none() {
                        version = html_version;
                    }
                    if commit.is_none() {
                        commit = html_commit;
                    }
                }
            }
            Err(err) => {
                last_err = Some(err);
            }
        }

        if version.is_none() && commit.is_none() {
            return Err(last_err.unwrap_or_else(|| anyhow!("version fetch failed")));
        }

        Ok(VersionInfo { version, commit })
    }

    /// Fetch the current Discourse version (best-effort). Uses only
    /// `/about.json`, avoiding the homepage request that `fetch_version_info`
    /// makes to extract the commit hash.
    pub fn fetch_version(&self) -> Result<Option<String>> {
        let response = self.get("/about.json")?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading about.json response body")?;
        if !status.is_success() {
            return Ok(None);
        }
        let body: AboutResponse =
            serde_json::from_str(&text).context("parsing about.json for version")?;
        Ok(body.about.version.or(body.about.installed_version))
    }
}

fn extract_html_title(html: &str) -> Option<String> {
    let haystack = html.as_bytes();
    let mut lower = Vec::with_capacity(haystack.len());
    for &byte in haystack {
        lower.push(byte.to_ascii_lowercase());
    }
    let open_tag = b"<title>";
    let close_tag = b"</title>";
    let start = find_subslice(&lower, open_tag)? + open_tag.len();
    let end = find_subslice(&lower[start..], close_tag)? + start;
    let title = String::from_utf8_lossy(&haystack[start..end])
        .trim()
        .to_string();
    if title.is_empty() { None } else { Some(title) }
}

fn extract_meta_content(html: &str, name: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let name_attr = format!("name=\"{}\"", name.to_ascii_lowercase());
    let name_attr_single = format!("name='{}'", name.to_ascii_lowercase());

    let mut start = 0;
    while let Some(pos) = lower[start..].find("<meta") {
        let tag_start = start + pos;
        let rest = &lower[tag_start..];
        let tag_end = rest.find('>')? + tag_start;
        let tag_lower = &lower[tag_start..tag_end];
        if tag_lower.contains(&name_attr) || tag_lower.contains(&name_attr_single) {
            let tag_original = &html[tag_start..tag_end];
            if let Some(value) = extract_attr_value(tag_original, "content") {
                return Some(value);
            }
        }
        start = tag_end + 1;
    }
    None
}

fn extract_attr_value(tag: &str, attr: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let attr_eq = format!("{}=", attr.to_ascii_lowercase());
    let pos = lower.find(&attr_eq)? + attr_eq.len();
    let rest = &tag[pos..];
    let mut chars = rest.chars();
    let quote = chars.next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let value: String = chars.take_while(|c| *c != quote).collect();
    if value.is_empty() { None } else { Some(value) }
}

fn parse_generator_content(content: &str) -> (Option<String>, Option<String>) {
    let mut version = None;
    let mut commit = None;

    if let Some(rest) = content.strip_prefix("Discourse ") {
        let ver = rest.split(" - ").next().map(|s| s.trim()).unwrap_or("");
        if !ver.is_empty() {
            version = Some(ver.to_string());
        }
    }

    if let Some(idx) = content.find("version ") {
        let tail = &content[idx + "version ".len()..];
        let hash = tail.split_whitespace().next().unwrap_or("");
        if !hash.is_empty() {
            commit = Some(hash.to_string());
        }
    }

    (version, commit)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Buffer a response body with an explicit size ceiling.
///
/// `reqwest`'s own `text()` reads until the server stops sending. Reading
/// through a capped `Read` bounds the allocation regardless of what the
/// server claims in `Content-Length`, which a hostile host controls anyway.
pub(crate) trait ResponseBody {
    /// Read the body as UTF-8, erroring if it exceeds [`MAX_BODY_BYTES`].
    fn text_capped(self) -> Result<String>;
}

impl ResponseBody for Response {
    fn text_capped(self) -> Result<String> {
        let url = self.url().to_string();
        // Read one byte past the cap so hitting it is distinguishable from a
        // body that is exactly the maximum size.
        let mut buf = Vec::new();
        self.take(MAX_BODY_BYTES + 1)
            .read_to_end(&mut buf)
            .context("reading response body")?;
        decode_capped_body(buf, MAX_BODY_BYTES, &url)
    }
}

/// Decide whether a buffered body is acceptable, and decode it.
///
/// Split out from [`ResponseBody::text_capped`] so the limit and encoding
/// rules are testable without a live server or a 64 MiB fixture.
fn decode_capped_body(buf: Vec<u8>, limit: u64, url: &str) -> Result<String> {
    if buf.len() as u64 > limit {
        return Err(anyhow!(
            "response body from {} exceeded the {} byte limit; refusing to buffer it",
            url,
            limit
        ));
    }
    String::from_utf8(buf).map_err(|_| anyhow!("response body from {} was not valid UTF-8", url))
}

/// Invite links, webhook secrets and redirect URLs must stay out of errors,
/// including errors from reading the body or exhausting rate-limit retries.
pub(super) fn sensitive_body(action: &str, result: Result<Response>) -> Result<String> {
    let response = result.map_err(|error| match error.downcast::<reqwest::Error>() {
        Ok(error) => anyhow!(error.without_url()).context(format!("sending {action} request")),
        Err(_) => anyhow!("{action} request failed (details redacted)"),
    })?;
    let status = response.status();
    if !status.is_success() {
        return Err(http_error(
            &format!("{action} request"),
            status,
            "response body redacted",
        ));
    }
    response
        .text_capped()
        .map_err(|_| anyhow!("reading {action} response failed (details redacted)"))
}

/// Serde errors can quote the rejected value. Report only its position.
pub(super) fn sensitive_json<T: DeserializeOwned>(
    action: &str,
    result: Result<Response>,
) -> Result<T> {
    let text = sensitive_body(action, result)?;
    serde_json::from_str(&text).map_err(|error| {
        anyhow!(
            "parsing {action} response at line {} column {}",
            error.line(),
            error.column()
        )
    })
}

/// Require an explicit HTTP(S) authority. URL parsers repair `https:///token`
/// by treating the token as a host, which could expose it in CLI output.
pub(super) fn parse_http_url(value: &str) -> Option<Url> {
    let (scheme, rest) = value.split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        || rest.starts_with(['/', '\\'])
        || value.chars().any(char::is_control)
    {
        return None;
    }
    Url::parse(value).ok()
}

/// Follow redirects only within the forum's own origin.
///
/// The API key travels in a custom `Api-Key` header. reqwest strips only a
/// fixed set of well-known credential headers (`Authorization`, `Cookie`,
/// `Proxy-Authorization`, `WWW-Authenticate`) when a redirect crosses to a
/// different host; a custom header is not on that list and would be replayed
/// to wherever the forum points. A compromised or misconfigured Discourse
/// could then harvest an admin key with a single 302, so anything leaving the
/// configured origin is stopped and the 3xx handed back to the caller.
fn same_origin_redirect_policy(baseurl: &str) -> redirect::Policy {
    let origin = Url::parse(baseurl).ok();
    redirect::Policy::custom(move |attempt| {
        // An unparseable baseurl means we cannot prove same-origin, so never
        // follow. Requests still work; only redirects are refused.
        let Some(origin) = origin.as_ref() else {
            return attempt.stop();
        };
        if attempt.previous().len() >= MAX_REDIRECTS {
            return attempt.error("too many redirects");
        }
        if same_origin(origin, attempt.url()) {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

/// Compare scheme, host, and effective port. An `https` -> `http` downgrade on
/// the same host counts as cross-origin, since it would put the key in
/// cleartext.
fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Shared loop-detection and page-budget guard for every cursor-based "list
/// everything" pagination loop (category topics, deleted topics, private
/// messages, groups, Data Explorer). Each site normalises/validates its own
/// raw continuation path differently (`json_page_path`, a groups-specific
/// normaliser, Data Explorer's validate-in-place check), so `advance` takes
/// that as a closure rather than assuming one shape.
pub(super) struct PageCursor {
    label: &'static str,
    seen: HashSet<String>,
    pages: usize,
}

impl PageCursor {
    pub(super) fn new(label: &'static str) -> Self {
        Self {
            label,
            seen: HashSet::new(),
            pages: 0,
        }
    }

    /// Like [`PageCursor::new`], but seeded with a path already fetched
    /// outside the loop (e.g. a first page fetched before pagination
    /// begins), so that page counts as seen and already-paid-for.
    pub(super) fn seed(label: &'static str, first_path: String) -> Self {
        let mut seen = HashSet::new();
        seen.insert(first_path);
        Self {
            label,
            seen,
            pages: 1,
        }
    }

    /// Validate/normalise `raw_path` via `normalize`, then enforce loop
    /// detection and the page budget. Returns the normalised path to fetch.
    pub(super) fn advance(
        &mut self,
        raw_path: &str,
        normalize: impl FnOnce(&str) -> Result<String>,
    ) -> Result<String> {
        let path = normalize(raw_path)?;
        if !self.seen.insert(path.clone()) {
            return Err(anyhow!(
                "{} pagination loop detected: {raw_path}",
                self.label
            ));
        }
        self.pages += 1;
        if self.pages > MAX_PAGINATION_PAGES {
            return Err(anyhow!(
                "{} pagination exceeded {MAX_PAGINATION_PAGES} pages",
                self.label
            ));
        }
        Ok(path)
    }
}

/// Convert Discourse's extensionless continuation URLs to JSON endpoints and
/// reject absolute or otherwise untrusted paths.
pub(super) fn json_page_path(path: &str) -> Result<String> {
    if !path.starts_with('/') || path.starts_with("//") || path.contains('#') {
        return Err(anyhow!("invalid pagination URL from Discourse: {}", path));
    }
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    let route = if route.ends_with(".json") {
        route.to_string()
    } else {
        format!("{}.json", route.trim_end_matches('/'))
    };
    if query.is_empty() {
        Ok(route)
    } else {
        Ok(format!("{}?{}", route, query))
    }
}

#[cfg(test)]
mod body_cap_tests {
    use super::decode_capped_body;

    #[test]
    fn accepts_a_body_at_the_limit() {
        let body = decode_capped_body(b"hello".to_vec(), 5, "https://forum.example.com").unwrap();
        assert_eq!(body, "hello");
    }

    #[test]
    fn rejects_a_body_over_the_limit() {
        let err =
            decode_capped_body(b"hello!".to_vec(), 5, "https://forum.example.com").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("exceeded the 5 byte limit"), "got: {msg}");
        // The URL is useful for working out which forum misbehaved.
        assert!(msg.contains("forum.example.com"), "got: {msg}");
    }

    #[test]
    fn rejects_a_body_that_is_not_utf8() {
        let err =
            decode_capped_body(vec![0xff, 0xfe], 64, "https://forum.example.com").unwrap_err();
        assert!(err.to_string().contains("not valid UTF-8"));
    }
}

#[cfg(test)]
mod redirect_tests {
    use super::same_origin;
    use reqwest::Url;

    fn origins_match(a: &str, b: &str) -> bool {
        same_origin(&Url::parse(a).unwrap(), &Url::parse(b).unwrap())
    }

    #[test]
    fn follows_redirects_within_the_same_origin() {
        assert!(origins_match(
            "https://forum.example.com",
            "https://forum.example.com/t/42.json"
        ));
        // Explicit default port is still the same origin.
        assert!(origins_match(
            "https://forum.example.com",
            "https://forum.example.com:443/latest.json"
        ));
    }

    #[test]
    fn refuses_to_carry_the_api_key_off_origin() {
        // A hostile forum 302ing to its own collection endpoint.
        assert!(!origins_match(
            "https://forum.example.com",
            "https://attacker.example/steal"
        ));
        // Sibling subdomain is a different host.
        assert!(!origins_match(
            "https://forum.example.com",
            "https://evil.forum.example.com/"
        ));
        // Suffix confusion: attacker registers a domain ending in the origin.
        assert!(!origins_match(
            "https://forum.example.com",
            "https://forum.example.com.attacker.example/"
        ));
        // Downgrade to cleartext on the same host.
        assert!(!origins_match(
            "https://forum.example.com",
            "http://forum.example.com/"
        ));
        // Different port on the same host.
        assert!(!origins_match(
            "https://forum.example.com",
            "https://forum.example.com:8443/"
        ));
    }
}

#[cfg(test)]
mod pagination_tests {
    use super::json_page_path;

    #[test]
    fn converts_extensionless_pagination_paths() {
        assert_eq!(
            json_page_path("/c/support/6?page=1").unwrap(),
            "/c/support/6.json?page=1"
        );
        assert_eq!(
            json_page_path("/latest.json?page=2").unwrap(),
            "/latest.json?page=2"
        );
    }

    #[test]
    fn rejects_untrusted_pagination_urls() {
        assert!(json_page_path("https://attacker.example/page").is_err());
        assert!(json_page_path("//attacker.example/page").is_err());
    }
}
