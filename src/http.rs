pub(crate) mod media;

use std::net::IpAddr;
use std::ops::Range;
use std::time::{
    Duration,
    SystemTime,
};

use anyhow::{
    Context,
    Result,
    ensure,
};
use reqwest::header::*;
use reqwest::{
    Client,
    Response,
    StatusCode,
};
use url::Url;

use crate::files;

pub fn parse_url(input: &str) -> Result<Url> {
    let mut url = media_url(input)?;
    url.set_fragment(None);
    Ok(url)
}

// Some media pages identify the item in the fragment. Only strip it for HTTP.
pub(crate) fn media_url(input: &str) -> Result<Url> {
    let s = input.trim();
    let url = Url::parse(s).context("Enter an HTTP or HTTPS URL")?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && s.get(url.scheme().len()..)
                .is_some_and(|tail| tail.starts_with("://"))
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && !s.chars().any(|c| c.is_control() || c.is_whitespace()),
        "Enter an HTTP or HTTPS URL"
    );
    Ok(url)
}

pub(crate) fn client() -> Result<Client> {
    Ok(client_builder().build()?)
}
fn client_builder() -> reqwest::ClientBuilder {
    Client::builder()
        // Each redirect target must pass the manager's origin limit.
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(12))
        .read_timeout(Duration::from_secs(30))
        .user_agent(concat!("Brook/", env!("CARGO_PKG_VERSION")))
}

/// Reject non-public destinations supplied by an untrusted media publisher.
pub fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && a > 0
                && a < 224
                && !(a == 100 && (64..128).contains(&b))
                && !(a == 192 && b == 0 && c == 0)
                && !(a == 198 && (18..=19).contains(&b))
        }
        IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or_else(
            || {
                let [a, b, ..] = ip.segments();
                a & 0xe000 == 0x2000 && a != 0x2002 && (a, b) != (0x2001, 0x0db8)
            },
            |mapped| public_address(IpAddr::V4(mapped)),
        ),
    }
}

// Filter the addresses the connector actually uses. Checking an earlier DNS
// lookup would still let a publisher change the answer before the connection.
struct PublicDns;
impl reqwest::dns::Resolve for PublicDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|addr| public_address(addr.ip()))
                .collect::<Vec<_>>();
            Ok(Box::new(addresses.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

pub(crate) fn podcast_client() -> Result<Client> {
    Ok(client_builder()
        .no_proxy()
        .dns_resolver(std::sync::Arc::new(PublicDns))
        .build()?)
}

// IP literals bypass DNS. An explicitly added loopback feed can reference its
// own local files, but neither a remote feed nor Apple can opt into that.
pub(crate) fn podcast_target(feed: Option<&str>, url: &Url) -> Result<()> {
    let ip = match url.host().context("Missing podcast host")? {
        url::Host::Domain(_) => return Ok(()),
        url::Host::Ipv4(ip) => IpAddr::V4(ip),
        url::Host::Ipv6(ip) => IpAddr::V6(ip),
    };
    ensure!(
        public_address(ip)
            || (ip.is_loopback()
                && feed.is_some_and(|s| parse_url(s).is_ok_and(|f| f.origin() == url.origin()))),
        "Unsupported podcast address"
    );
    Ok(())
}

pub(crate) async fn podcast_document(
    client: &Client,
    mut url: Url,
    feed: Option<&str>,
    limit: usize,
) -> Result<Vec<u8>> {
    for _ in 0..=5 {
        podcast_target(feed, &url)?;
        let response = client
            .get(url)
            .header(ACCEPT_ENCODING, "identity")
            .send()
            .await
            .map_err(|e| e.without_url())?;
        match reply(response)? {
            Reply::Redirect(next) => url = next,
            Reply::Limited(_) => anyhow::bail!("Podcast server rate limit reached"),
            Reply::Response(mut r) => {
                status(&r)?;
                ensure!(
                    r.status() == StatusCode::OK,
                    "Expected a complete podcast document"
                );
                ensure!(
                    r.content_length().is_none_or(|n| n <= limit as u64),
                    "Podcast document too large"
                );
                let mut data = Vec::new();
                while let Some(bytes) = r.chunk().await.map_err(|e| e.without_url())? {
                    ensure!(
                        data.len() + bytes.len() <= limit,
                        "Podcast document too large"
                    );
                    data.extend_from_slice(&bytes);
                }
                return Ok(data);
            }
        }
    }
    anyhow::bail!("Too many podcast redirects")
}

/// A feed host can return a login or error page with HTTP 200. Publishing it
/// as a new episode would also allow removal of a previously downloaded file.
pub(crate) fn episode_response(response: &Response) -> Result<()> {
    if response.status().is_success() {
        ensure!(
            response.content_length() != Some(0),
            "Empty podcast episode"
        );
        if let Some(value) = header(response, CONTENT_TYPE) {
            let mime = value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            ensure!(
                mime.starts_with("audio/")
                    || matches!(
                        mime.as_str(),
                        "application/octet-stream"
                            | "binary/octet-stream"
                            | "application/ogg"
                            | "application/mp4"
                            | "video/mp4"
                            | "video/webm"
                    ),
                "Expected podcast audio"
            );
        }
    }
    Ok(())
}

pub(crate) fn strong(tag: &str) -> bool {
    tag.len() >= 2
        && tag.starts_with('"')
        && tag.ends_with('"')
        && tag[1..tag.len() - 1]
            .bytes()
            .all(|b| b == 33 || b >= 35 && b != 127)
}
fn header(r: &Response, key: HeaderName) -> Option<&str> {
    let mut values = r.headers().get_all(key).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}
fn encoding(r: &Response) -> Result<()> {
    ensure!(
        !r.headers().contains_key(CONTENT_ENCODING)
            || header(r, CONTENT_ENCODING).is_some_and(|v| v.eq_ignore_ascii_case("identity")),
        "Unsupported content encoding"
    );
    Ok(())
}
fn content_range(raw: &str, want: &Range<u64>) -> Result<u64> {
    let (unit, bounds) = raw.split_once(' ').context("Missing range unit")?;
    let (range, size) = bounds.split_once('/').context("Missing file size")?;
    ensure!(
        size.bytes().all(|b| b.is_ascii_digit()),
        "Invalid file size"
    );
    let size = size.parse::<u64>()?;
    let (first, last) = range.split_once('-').context("Missing range bounds")?;
    ensure!(
        unit.eq_ignore_ascii_case("bytes")
            && range.bytes().all(|b| b.is_ascii_digit() || b == b'-')
            && first.parse::<u64>()? == want.start
            && last.parse::<u64>()?.checked_add(1) == Some(want.end)
            && want.end <= size,
        "Invalid content range"
    );
    supported_size(size)
}

#[derive(Debug)]
pub(crate) enum Changed {
    Source,
    IfMatchFailed,
}
impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The source changed or no longer supports resuming")
    }
}
impl std::error::Error for Changed {}

pub(crate) struct Probe {
    pub name: String,
    pub source: String,
    pub total: Option<u64>,
    pub etag: Option<String>,
    pub full: Option<Response>,
}

fn status(r: &Response) -> Result<()> {
    r.error_for_status_ref().map_err(|e| e.without_url())?;
    ensure!(
        r.status() != StatusCode::OK || !r.headers().contains_key(CONTENT_RANGE),
        "Unexpected Content-Range in full response"
    );
    if r.headers().contains_key(CONTENT_LENGTH) {
        let v = header(r, CONTENT_LENGTH).context("Ambiguous Content-Length")?;
        ensure!(
            !v.is_empty()
                && v.bytes().all(|b| b.is_ascii_digit())
                && !r.headers().contains_key(TRANSFER_ENCODING),
            "Invalid Content-Length"
        );
        supported_size(v.parse().context("Invalid Content-Length")?)?;
    }
    encoding(r)
}
pub(crate) fn transient(e: &anyhow::Error) -> bool {
    if e.downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::UnexpectedEof)
    {
        return true;
    }
    e.downcast_ref::<reqwest::Error>().is_some_and(|e| {
        e.status()
            .is_some_and(|s| s.is_server_error() || s == StatusCode::REQUEST_TIMEOUT)
            || e.is_timeout()
            || e.is_connect()
            || e.is_body()
            || e.is_decode()
            || e.is_request() && e.status().is_none()
    })
}
fn retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if value.bytes().all(|c| c.is_ascii_digit()) {
        let delay = Duration::from_secs(value.parse().ok()?);
        now.checked_add(delay)?;
        return Some(delay);
    }
    let date = httpdate::parse_http_date(value).ok()?;
    Some(date.duration_since(now).unwrap_or_default())
}

pub(crate) enum Reply {
    Redirect(Url),
    Limited(Option<Duration>),
    Response(Response),
}

fn supported_size(n: u64) -> Result<u64> {
    ensure!(n <= i64::MAX as u64, "Unsupported file size");
    Ok(n)
}

fn redirect(current: &Url, location: &str) -> Result<Url> {
    let next = current
        .join(location)
        .context("Invalid redirect location")?;
    let next = parse_url(next.as_str())?;
    ensure!(
        current.scheme() != "https" || next.scheme() == "https",
        "Blocked insecure redirect from HTTPS to HTTP"
    );
    Ok(next)
}

fn reply(r: Response) -> Result<Reply> {
    if r.status() == StatusCode::TOO_MANY_REQUESTS {
        let delay = header(&r, RETRY_AFTER).and_then(|v| retry_after(v, SystemTime::now()));
        return Ok(Reply::Limited(delay));
    }
    if matches!(r.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
        let location = header(&r, LOCATION).context("Missing redirect location")?;
        return Ok(Reply::Redirect(redirect(r.url(), location)?));
    }
    Ok(Reply::Response(r))
}

pub(crate) fn inspect(r: Response) -> Result<Probe> {
    let name = files::filename(r.url(), header(&r, CONTENT_DISPOSITION));
    let source = r.url().to_string();
    if r.status() == StatusCode::RANGE_NOT_SATISFIABLE
        && header(&r, CONTENT_RANGE) == Some("bytes */0")
    {
        return Ok(Probe {
            name,
            source,
            total: Some(0),
            etag: None,
            full: None,
        });
    }
    if matches!(r.status().as_u16(), 412 | 416) {
        return Err(Changed::Source.into());
    }
    status(&r)?;
    match r.status() {
        StatusCode::OK => Ok(Probe {
            name,
            source,
            total: r.content_length(),
            etag: None,
            full: Some(r),
        }),
        StatusCode::PARTIAL_CONTENT => {
            ensure!(
                r.content_length().is_none_or(|n| n == 1),
                "Unexpected probe length"
            );
            let range = header(&r, CONTENT_RANGE).context("Missing Content-Range")?;
            if range.eq_ignore_ascii_case("bytes 0-0/*") {
                return Ok(Probe {
                    name,
                    source,
                    total: None,
                    etag: None,
                    full: None,
                });
            }
            let total = content_range(range, &(0..1))?;
            let etag = header(&r, ETAG).filter(|s| strong(s)).map(str::to_owned);
            Ok(Probe {
                name,
                source,
                total: Some(total),
                etag,
                full: None,
            })
        }
        _ => anyhow::bail!("Unexpected response to range probe"),
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Request<'a> {
    Probe,
    File {
        source: &'a str,
        range: Option<&'a Range<u64>>,
        total: Option<u64>,
        etag: Option<&'a str>,
    },
}

pub(crate) async fn get(client: &Client, url: &Url, request: Request<'_>) -> Result<Reply> {
    let mut req = client.get(url.clone()).header(ACCEPT_ENCODING, "identity");
    let Request::File {
        source,
        range,
        total,
        etag,
    } = request
    else {
        let r = req
            .header(RANGE, "bytes=0-0")
            .send()
            .await
            .map_err(|e| e.without_url())?;
        return reply(r);
    };
    if let Some(r) = range {
        req = req
            .header(RANGE, format!("bytes={}-{}", r.start, r.end - 1))
            .header(IF_MATCH, etag.context("Missing strong ETag")?);
    }
    let response = req.send().await.map_err(|e| e.without_url())?;
    match (response.status(), range.is_some()) {
        (StatusCode::PRECONDITION_FAILED, true) => return Err(Changed::IfMatchFailed.into()),
        (StatusCode::PRECONDITION_FAILED | StatusCode::RANGE_NOT_SATISFIABLE, _)
        | (StatusCode::OK, true) => return Err(Changed::Source.into()),
        _ => {}
    }
    let response = match reply(response)? {
        Reply::Response(response) => response,
        other => return Ok(other),
    };
    status(&response)?;
    if let Some(range) = range {
        let actual = header(&response, CONTENT_RANGE).and_then(|s| content_range(s, range).ok());
        if response.status() != StatusCode::PARTIAL_CONTENT
            || actual.is_none()
            || actual != total
            || response.url().as_str() != source
            || header(&response, ETAG) != etag
            || response
                .content_length()
                .is_some_and(|n| n != range.end - range.start)
        {
            return Err(Changed::Source.into());
        }
    } else {
        ensure!(
            response.status() == StatusCode::OK,
            "Expected a complete file"
        );
        if let Some(n) = total
            && response.content_length().is_some_and(|m| m != n)
        {
            return Err(Changed::Source.into());
        }
    }
    Ok(Reply::Response(response))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retry_after_accepts_seconds_and_http_dates() {
        let now = httpdate::parse_http_date("Wed, 21 Oct 2015 07:27:00 GMT").unwrap();
        for (value, seconds) in [
            ("3600", 3600),
            ("0", 0),
            ("Wed, 21 Oct 2015 07:28:00 GMT", 60),
            ("Wed, 21 Oct 2015 07:26:00 GMT", 0),
        ] {
            assert_eq!(retry_after(value, now), Some(Duration::from_secs(seconds)));
        }
        for invalid in [
            "",
            "-1",
            "+1",
            "1.5",
            "soon",
            "1, 2",
            "18446744073709551616",
        ] {
            assert_eq!(retry_after(invalid, now), None);
        }
    }

    #[test]
    fn validates_links_before_adding() {
        for input in [
            "http:foo",
            "ftp://files.test",
            "https://a:b@host",
            "http://a b",
        ] {
            assert!(parse_url(input).is_err());
        }
        assert_eq!(
            parse_url(" HTTPS://Example.org:443/path#frag ")
                .unwrap()
                .as_str(),
            "https://example.org/path"
        );
    }

    #[test]
    fn redirects_never_downgrade_or_log_credentials() {
        let src = parse_url("https://example.test/a?token=private").unwrap();
        let err = redirect(&src, "http://example.test/b?key=private").unwrap_err();
        assert!(!format!("{err:#}").contains("private"));
        assert!(redirect(&src, "/b").is_ok());
        assert!(redirect(&parse_url("http://example.test").unwrap(), "/b").is_ok());
        assert!(redirect(&src, "https://other.example.test/a").is_ok());
    }
    #[test]
    fn range_bounds() {
        for bad in [
            "bytes 0-10/18446744073709551615",
            "bytes 0-10/5",
            "bytes 0-10/*",
            "bytes 1-10/11",
            "bytes 0-11/12",
            "bytes 0-10/10",
            "bytes +0-10/11",
            "bytes 0-10/+11",
        ] {
            assert!(content_range(bad, &(0..11)).is_err())
        }
        assert_eq!(content_range("bytes 0-10/11", &(0..11)).unwrap(), 11);
        assert!(strong("\"v1\""));
        assert!(!strong("W/\"v1\""));
    }
}
