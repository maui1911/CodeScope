//! Finds the newest CodeScope release for the in-app updater.
//!
//! The check reads github.com's `releases/latest` redirect and probes the
//! release's download URL, so it never spends the REST API's 60 calls per
//! hour that a network without sign-in shares. The API is the fallback for
//! when the website route fails, and its rate-limit headers tell the caller
//! when to try again. The download + atomic-swap half lives in the binary
//! crate (`src/update.rs`).

use std::fmt;
use std::time::Duration;

use anyhow::{Context, anyhow};
use reqwest::StatusCode;
use reqwest::blocking::{Client, Response};
use reqwest::header::{ACCEPT, HeaderMap, LOCATION};
use semver::Version;
use serde::Deserialize;

/// Repository in `owner/name` form. Public so the binary crate can
/// reference it when composing the "release notes" URL.
pub const REPO_OWNER: &str = "maui1911";
pub const REPO_NAME: &str = "CodeScope";

/// Metadata about a single GitHub Release that's newer than the
/// running binary. Carried from the poll to the toast surface and
/// then to the apply step. `archive_url` is the platform-specific
/// download (zip on Windows, tar.gz elsewhere); `release_notes_url`
/// is the human-readable page we open if the user clicks through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: Version,
    pub tag: String,
    pub archive_url: String,
    pub archive_name: String,
    pub release_notes_url: String,
}

/// Base URLs the check asks: GitHub in production, a loopback server in tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoints {
    /// Website root without a trailing slash; the release redirect and the downloads.
    pub web: String,
    /// REST API root without a trailing slash; asked only when the website route fails.
    pub api: String,
}

impl Endpoints {
    /// `https://github.com` and `https://api.github.com`.
    pub fn github() -> Self {
        Self {
            web: "https://github.com".into(),
            api: "https://api.github.com".into(),
        }
    }
}

/// Which route answered a check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// The website's release redirect, outside the API's rate limit.
    Web,
    /// The REST API, after the website route failed with `web_error`.
    Api { web_error: String },
}

/// A check that got an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checked {
    /// `None` when the running build is current, or the newer release has no archive for
    /// this platform yet.
    pub update: Option<ReleaseInfo>,
    pub route: Route,
}

/// Why a check got no answer.
#[derive(Debug)]
pub enum CheckError {
    /// GitHub refused for now; `reset_at` is the Unix second the first route works again.
    RateLimited { reset_at: u64 },
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for CheckError {
    fn from(err: anyhow::Error) -> Self {
        CheckError::Failed(err)
    }
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckError::RateLimited { reset_at } => {
                write!(f, "GitHub's rate limit is used up until Unix second {reset_at}")
            }
            CheckError::Failed(err) => write!(f, "{err:#}"),
        }
    }
}

/// File name of this platform's release archive for `tag`; `None` on a platform
/// CodeScope publishes no archive for.
pub fn archive_name(tag: &str) -> Option<String> {
    archive_name_for(std::env::consts::OS, std::env::consts::ARCH, tag)
}

fn archive_name_for(os: &str, arch: &str, tag: &str) -> Option<String> {
    match (os, arch) {
        ("windows", _) => Some(format!("CodeScope-{tag}-windows.zip")),
        ("linux", "x86_64") => Some("codescope-x86_64-unknown-linux-gnu.tar.gz".into()),
        ("macos", "aarch64") => Some("codescope-aarch64-apple-darwin.tar.gz".into()),
        ("macos", "x86_64") => Some("codescope-x86_64-apple-darwin.tar.gz".into()),
        _ => None,
    }
}

/// Whether `latest` replaces `current`: it is newer, and a stable build never moves to a
/// pre-release.
pub fn offers_update(latest: &Version, current: &Version) -> bool {
    (latest.pre.is_empty() || !current.pre.is_empty()) && latest > current
}

fn tag_from_latest_location(location: &str) -> Option<&str> {
    let (_, tag) = location.rsplit_once("/releases/tag/")?;
    let plain = !tag.is_empty() && !tag.contains(['/', '?', '#']);
    plain.then_some(tag)
}

fn rate_limit_reset(status: StatusCode, headers: &HeaderMap, now: u64) -> Option<u64> {
    if status != StatusCode::FORBIDDEN && status != StatusCode::TOO_MANY_REQUESTS {
        return None;
    }
    let number = |name: &str| headers.get(name)?.to_str().ok()?.trim().parse::<u64>().ok();
    if let Some(after) = number("retry-after") {
        return Some(now.saturating_add(after));
    }
    if number("x-ratelimit-remaining") == Some(0) {
        return number("x-ratelimit-reset");
    }
    None
}

/// Ask GitHub for the newest release; `now` is the Unix second a `retry-after` counts from.
pub fn check_latest(current: &Version, now: u64) -> Result<Checked, CheckError> {
    check_latest_at(&Endpoints::github(), current, now)
}

/// [`check_latest`] against `endpoints`.
pub fn check_latest_at(
    endpoints: &Endpoints,
    current: &Version,
    now: u64,
) -> Result<Checked, CheckError> {
    let client = http_client(current)?;
    let web_error = match check_website(&client, endpoints, current, now) {
        Ok(update) => return Ok(Checked { update, route: Route::Web }),
        Err(err) => err,
    };
    match check_api(&client, endpoints, current, now) {
        Ok(update) => Ok(Checked {
            update,
            route: Route::Api { web_error: web_error.to_string() },
        }),
        Err(api_error) => Err(either_failure(endpoints, web_error, api_error)),
    }
}

fn http_client(current: &Version) -> anyhow::Result<Client> {
    Client::builder()
        .user_agent(format!("CodeScope/{current}"))
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
        .build()
        .context("build the HTTP client")
}

fn check_website(
    client: &Client,
    endpoints: &Endpoints,
    current: &Version,
    now: u64,
) -> Result<Option<ReleaseInfo>, CheckError> {
    let latest_url = format!("{}/{REPO_OWNER}/{REPO_NAME}/releases/latest", endpoints.web);
    let response = send(client.get(&latest_url), now)?;
    let status = response.status();
    if !status.is_redirection() {
        return Err(anyhow!("{latest_url} answered {status} instead of a redirect").into());
    }
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| anyhow!("{latest_url} redirected without a Location"))?;
    let tag = tag_from_latest_location(location)
        .ok_or_else(|| anyhow!("{latest_url} redirected to {location}, not to a release"))?;
    let Some(info) = newer_release(endpoints, tag, current)? else {
        return Ok(None);
    };

    let probe = send(client.head(&info.archive_url), now)?;
    match probe.status() {
        StatusCode::NOT_FOUND => Ok(None),
        status if status.is_redirection() || status.is_success() => Ok(Some(info)),
        status => Err(anyhow!("{} answered {status}", info.archive_url).into()),
    }
}

fn check_api(
    client: &Client,
    endpoints: &Endpoints,
    current: &Version,
    now: u64,
) -> Result<Option<ReleaseInfo>, CheckError> {
    #[derive(Deserialize)]
    struct Release {
        tag_name: String,
        #[serde(default)]
        assets: Vec<Asset>,
    }
    #[derive(Deserialize)]
    struct Asset {
        name: String,
    }

    let url = format!("{}/repos/{REPO_OWNER}/{REPO_NAME}/releases/latest", endpoints.api);
    let response = send(client.get(&url).header(ACCEPT, "application/vnd.github+json"), now)?;
    if !response.status().is_success() {
        return Err(anyhow!("{url} answered {}", response.status()).into());
    }
    let body = response.text().with_context(|| format!("read {url}"))?;
    let release: Release = serde_json::from_str(&body)
        .with_context(|| format!("{url} answered something other than a release"))?;
    let Some(info) = newer_release(endpoints, &release.tag_name, current)? else {
        return Ok(None);
    };
    let published = release.assets.iter().any(|asset| asset.name == info.archive_name);
    Ok(published.then_some(info))
}

/// The release `tag` stands for when it replaces `current`, with its archive on the website.
fn newer_release(
    endpoints: &Endpoints,
    tag: &str,
    current: &Version,
) -> Result<Option<ReleaseInfo>, CheckError> {
    let version = Version::parse(tag.trim_start_matches('v'))
        .with_context(|| format!("release tag {tag} is no version"))?;
    if !offers_update(&version, current) {
        return Ok(None);
    }
    let archive_name = archive_name(tag).ok_or_else(|| {
        anyhow!(
            "CodeScope publishes no release archive for {} {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;
    let release = format!("{}/{REPO_OWNER}/{REPO_NAME}/releases", endpoints.web);
    Ok(Some(ReleaseInfo {
        version,
        tag: tag.to_owned(),
        archive_url: format!("{release}/download/{tag}/{archive_name}"),
        archive_name,
        release_notes_url: format!("{release}/tag/{tag}"),
    }))
}

fn send(request: reqwest::blocking::RequestBuilder, now: u64) -> Result<Response, CheckError> {
    let response = request.send().map_err(anyhow::Error::from)?;
    match rate_limit_reset(response.status(), response.headers(), now) {
        Some(reset_at) => Err(CheckError::RateLimited { reset_at }),
        None => Ok(response),
    }
}

fn either_failure(endpoints: &Endpoints, web: CheckError, api: CheckError) -> CheckError {
    use CheckError::{Failed, RateLimited};
    match (web, api) {
        (RateLimited { reset_at: web }, RateLimited { reset_at: api }) => {
            RateLimited { reset_at: web.min(api) }
        }
        (limited @ RateLimited { .. }, Failed(_)) | (Failed(_), limited @ RateLimited { .. }) => {
            limited
        }
        (Failed(web), Failed(api)) => Failed(anyhow!(
            "{}: {web:#}; {}: {api:#}",
            endpoints.web,
            endpoints.api
        )),
    }
}

#[cfg(test)]
mod pure_tests {
    use super::*;
    use reqwest::header::HeaderValue;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn newer_stable_is_offered() {
        assert!(offers_update(&v("0.10.0"), &v("0.9.0")));
    }

    #[test]
    fn same_version_is_not_offered() {
        assert!(!offers_update(&v("0.9.0"), &v("0.9.0")));
    }

    #[test]
    fn older_version_is_not_offered() {
        assert!(!offers_update(&v("0.8.1"), &v("0.9.0")));
    }

    #[test]
    fn stable_build_skips_a_prerelease() {
        assert!(!offers_update(&v("0.10.0-rc.1"), &v("0.9.0")));
    }

    #[test]
    fn prerelease_build_moves_to_the_stable_release() {
        assert!(offers_update(&v("0.3.0"), &v("0.3.0-rc.14")));
    }

    #[test]
    fn tag_comes_from_the_release_redirect() {
        let location = "https://github.com/maui1911/CodeScope/releases/tag/v0.9.0";
        assert_eq!(tag_from_latest_location(location), Some("v0.9.0"));
    }

    #[test]
    fn redirect_without_a_tag_has_none() {
        let location = "https://github.com/maui1911/CodeScope/releases";
        assert_eq!(tag_from_latest_location(location), None);
        assert_eq!(tag_from_latest_location("https://github.com/x/releases/tag/"), None);
    }

    #[test]
    fn redirect_with_more_than_a_tag_has_none() {
        let location = "https://github.com/maui1911/CodeScope/releases/tag/v0.9.0?after=1";
        assert_eq!(tag_from_latest_location(location), None);
        let nested = "https://github.com/maui1911/CodeScope/releases/tag/v0.9.0/assets";
        assert_eq!(tag_from_latest_location(nested), None);
    }

    #[test]
    fn windows_archive_carries_the_tag() {
        assert_eq!(
            archive_name_for("windows", "x86_64", "v0.9.0").as_deref(),
            Some("CodeScope-v0.9.0-windows.zip")
        );
    }

    #[test]
    fn unix_archives_are_named_after_the_target() {
        assert_eq!(
            archive_name_for("linux", "x86_64", "v0.9.0").as_deref(),
            Some("codescope-x86_64-unknown-linux-gnu.tar.gz")
        );
        assert_eq!(
            archive_name_for("macos", "aarch64", "v0.9.0").as_deref(),
            Some("codescope-aarch64-apple-darwin.tar.gz")
        );
        assert_eq!(
            archive_name_for("macos", "x86_64", "v0.9.0").as_deref(),
            Some("codescope-x86_64-apple-darwin.tar.gz")
        );
    }

    #[test]
    fn unpublished_platform_has_no_archive() {
        assert_eq!(archive_name_for("linux", "aarch64", "v0.9.0"), None);
        assert_eq!(archive_name_for("freebsd", "x86_64", "v0.9.0"), None);
    }

    #[test]
    fn host_platform_has_an_archive() {
        assert!(archive_name("v0.9.0").is_some());
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, HeaderValue::from_static(value));
        }
        map
    }

    #[test]
    fn used_up_limit_resets_at_its_reset_header() {
        let map = headers(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "1796031900")]);
        let reset = rate_limit_reset(StatusCode::FORBIDDEN, &map, 1_796_030_000);
        assert_eq!(reset, Some(1_796_031_900));
    }

    #[test]
    fn retry_after_counts_from_now() {
        let map = headers(&[("retry-after", "30")]);
        assert_eq!(rate_limit_reset(StatusCode::TOO_MANY_REQUESTS, &map, 1_000), Some(1_030));
    }

    #[test]
    fn retry_after_wins_over_the_reset_header() {
        let map = headers(&[
            ("retry-after", "30"),
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", "5000"),
        ]);
        assert_eq!(rate_limit_reset(StatusCode::FORBIDDEN, &map, 1_000), Some(1_030));
    }

    #[test]
    fn forbidden_without_limit_headers_is_no_rate_limit() {
        assert_eq!(rate_limit_reset(StatusCode::FORBIDDEN, &HeaderMap::new(), 1_000), None);
        let left = headers(&[("x-ratelimit-remaining", "12"), ("x-ratelimit-reset", "5000")]);
        assert_eq!(rate_limit_reset(StatusCode::FORBIDDEN, &left, 1_000), None);
    }

    #[test]
    fn success_is_no_rate_limit() {
        let map = headers(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "5000")]);
        assert_eq!(rate_limit_reset(StatusCode::OK, &map, 1_000), None);
    }
}

#[cfg(test)]
mod check_tests {
    use super::*;
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    const NOW: u64 = 1_796_030_000;
    const LATEST: &str = "/maui1911/CodeScope/releases/latest";
    const API_LATEST: &str = "/api/repos/maui1911/CodeScope/releases/latest";

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    fn download_path(tag: &str) -> String {
        let name = archive_name(tag).expect("host platform has an archive");
        format!("/maui1911/CodeScope/releases/download/{tag}/{name}")
    }

    fn reply(status: &str, headers: &[(&str, String)], body: &str) -> String {
        let mut out = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        for (name, value) in headers {
            out.push_str(&format!("{name}: {value}\r\n"));
        }
        out.push_str("\r\n");
        out.push_str(body);
        out
    }

    fn not_found() -> String {
        reply("404 Not Found", &[], "")
    }

    /// Loopback server that answers each `METHOD /path` request through `route`.
    struct Server {
        endpoints: Endpoints,
        requests: Arc<Mutex<Vec<String>>>,
    }

    impl Server {
        fn start(route: impl Fn(&str, &str, &str) -> String + Send + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            let base = format!("http://{}", listener.local_addr().expect("addr"));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&requests);
            let server_base = base.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { break };
                    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                    let mut request_line = String::new();
                    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                        continue;
                    }
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                    }
                    let mut parts = request_line.split_whitespace();
                    let method = parts.next().unwrap_or_default().to_owned();
                    let path = parts.next().unwrap_or_default().to_owned();
                    seen.lock().unwrap().push(format!("{method} {path}"));
                    let _ = stream.write_all(route(&server_base, &method, &path).as_bytes());
                    let _ = stream.flush();
                }
            });
            Self {
                endpoints: Endpoints {
                    api: format!("{base}/api"),
                    web: base,
                },
                requests,
            }
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    fn redirect_to_tag(base: &str, tag: &str) -> String {
        let location = format!("{base}/maui1911/CodeScope/releases/tag/{tag}");
        reply("302 Found", &[("Location", location)], "")
    }

    fn api_release(tag: &str, asset: &str) -> String {
        let body = format!(r#"{{"tag_name":"{tag}","assets":[{{"name":"{asset}"}}]}}"#);
        reply("200 OK", &[("Content-Type", "application/json".into())], &body)
    }

    fn used_up_api_limit(reset_at: u64) -> String {
        reply(
            "403 Forbidden",
            &[
                ("X-RateLimit-Limit", "60".into()),
                ("X-RateLimit-Remaining", "0".into()),
                ("X-RateLimit-Used", "60".into()),
                ("X-RateLimit-Reset", reset_at.to_string()),
            ],
            r#"{"message":"API rate limit exceeded for 127.0.0.1."}"#,
        )
    }

    #[test]
    fn website_route_offers_a_newer_release_without_asking_the_api() {
        let download = download_path("v0.10.0");
        let server = Server::start(move |base, method, path| match (method, path) {
            ("GET", LATEST) => redirect_to_tag(base, "v0.10.0"),
            ("HEAD", p) if p == download => {
                reply("302 Found", &[("Location", "https://assets.example/x".into())], "")
            }
            _ => used_up_api_limit(NOW + 1_140),
        });

        let checked = check_latest_at(&server.endpoints, &v("0.9.0"), NOW).expect("check");

        let name = archive_name("v0.10.0").unwrap();
        assert_eq!(
            checked,
            Checked {
                update: Some(ReleaseInfo {
                    version: v("0.10.0"),
                    tag: "v0.10.0".into(),
                    archive_url: format!("{}{}", server.endpoints.web, download_path("v0.10.0")),
                    archive_name: name,
                    release_notes_url: format!(
                        "{}/maui1911/CodeScope/releases/tag/v0.10.0",
                        server.endpoints.web
                    ),
                }),
                route: Route::Web,
            }
        );
        assert!(
            server.requests().iter().all(|r| !r.contains("/api/")),
            "{:?}",
            server.requests()
        );
    }

    #[test]
    fn current_build_is_up_to_date_after_one_request() {
        let server = Server::start(|base, method, path| match (method, path) {
            ("GET", LATEST) => redirect_to_tag(base, "v0.9.0"),
            _ => not_found(),
        });

        let checked = check_latest_at(&server.endpoints, &v("0.9.0"), NOW).expect("check");

        assert_eq!(checked, Checked { update: None, route: Route::Web });
        assert_eq!(server.requests(), vec![format!("GET {LATEST}")]);
    }

    #[test]
    fn newer_release_without_this_platforms_archive_offers_nothing() {
        let server = Server::start(|base, method, path| match (method, path) {
            ("GET", LATEST) => redirect_to_tag(base, "v0.10.0"),
            _ => not_found(),
        });

        let checked = check_latest_at(&server.endpoints, &v("0.9.0"), NOW).expect("check");

        assert_eq!(checked, Checked { update: None, route: Route::Web });
    }

    #[test]
    fn unexpected_website_answer_falls_back_to_the_api() {
        let name = archive_name("v0.10.0").unwrap();
        let server = Server::start(move |_, method, path| match (method, path) {
            ("GET", LATEST) => reply("200 OK", &[], "<html>"),
            ("GET", API_LATEST) => api_release("v0.10.0", &name),
            _ => not_found(),
        });

        let checked = check_latest_at(&server.endpoints, &v("0.9.0"), NOW).expect("check");

        let update = checked.update.expect("an update");
        assert_eq!(update.tag, "v0.10.0");
        assert_eq!(
            update.archive_url,
            format!("{}{}", server.endpoints.web, download_path("v0.10.0")),
            "the download stays off the API"
        );
        assert!(matches!(checked.route, Route::Api { .. }), "{:?}", checked.route);
    }

    #[test]
    fn api_release_without_this_platforms_archive_offers_nothing() {
        let server = Server::start(|_, method, path| match (method, path) {
            ("GET", API_LATEST) => api_release("v0.10.0", "CodeScope-v0.10.0-setup.exe"),
            _ => reply("500 Internal Server Error", &[], ""),
        });

        let checked = check_latest_at(&server.endpoints, &v("0.9.0"), NOW).expect("check");

        assert_eq!(checked.update, None);
    }

    #[test]
    fn used_up_api_limit_reports_when_github_lifts_it() {
        let server = Server::start(|_, method, path| match (method, path) {
            ("GET", API_LATEST) => used_up_api_limit(NOW + 1_140),
            _ => reply("500 Internal Server Error", &[], ""),
        });

        let err = check_latest_at(&server.endpoints, &v("0.9.0"), NOW).unwrap_err();

        assert!(
            matches!(err, CheckError::RateLimited { reset_at } if reset_at == NOW + 1_140),
            "{err:?}"
        );
    }

    #[test]
    fn earliest_lift_wins_when_both_routes_are_limited() {
        let server = Server::start(|_, method, path| match (method, path) {
            ("GET", LATEST) => reply("429 Too Many Requests", &[("Retry-After", "60".into())], ""),
            ("GET", API_LATEST) => used_up_api_limit(NOW + 1_140),
            _ => not_found(),
        });

        let err = check_latest_at(&server.endpoints, &v("0.9.0"), NOW).unwrap_err();

        assert!(
            matches!(err, CheckError::RateLimited { reset_at } if reset_at == NOW + 60),
            "{err:?}"
        );
    }

    #[test]
    fn failing_routes_both_say_what_went_wrong() {
        let server = Server::start(|_, method, path| match (method, path) {
            ("GET", LATEST) => reply("503 Service Unavailable", &[], ""),
            _ => reply("500 Internal Server Error", &[], ""),
        });

        let err = check_latest_at(&server.endpoints, &v("0.9.0"), NOW).unwrap_err();

        let message = err.to_string();
        assert!(matches!(err, CheckError::Failed(_)), "{err:?}");
        assert!(message.contains("503"), "{message}");
        assert!(message.contains("500"), "{message}");
    }
}
