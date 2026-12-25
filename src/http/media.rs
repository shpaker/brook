//! HTTP media tracks can resume by range only with an exact source and strong validator.
use serde::{
    Deserialize,
    Serialize,
};
use tokio::sync::watch;

use super::*;

#[derive(Serialize, Deserialize)]
struct Validator {
    // CDN query parameters often contain short-lived credentials.
    source: String,
    etag: String,
    length: u64,
}

pub(crate) struct Track<'a> {
    pub url: &'a str,
    pub headers: &'a serde_json::Value,
}
impl Track<'_> {
    pub fn transfer(
        self,
        offset: u64,
        validator: &mut Option<String>,
        stop: &watch::Receiver<bool>,
        mut receive: impl FnMut(u64, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let mut cancel = stop.clone();
        let future = async {
            let (mut response, start, expected) = self.open(offset, validator).await?;
            let mut cursor = start;

            while let Some(bytes) = response.chunk().await.map_err(|e| e.without_url())? {
                ensure!(
                    expected.is_none_or(|len| bytes.len() as u64 <= len.saturating_sub(cursor)),
                    Changed::Source
                );
                receive(cursor, &bytes)?;
                cursor += bytes.len() as u64;
            }
            ensure!(expected.is_none_or(|len| len == cursor), Changed::Source);
            ensure!(cursor >= offset, Changed::Source);
            ensure!(cursor > 0, "Empty media response");
            Ok(())
        };
        // Called from the manager's blocking media worker. Keep the network wait cancellable.
        tokio::runtime::Handle::current().block_on(async {
            tokio::select! {
                biased;
                _=cancel.wait_for(|b|*b)=>anyhow::bail!("Stopped"),
                result=future=>result,
            }
        })
    }

    async fn open(
        self,
        offset: u64,
        validator: &mut Option<String>,
    ) -> Result<(Response, u64, Option<u64>)> {
        let client = client()?;
        let mut url = parse_url(self.url)?;
        let old = validator
            .as_deref()
            .map(serde_json::from_str::<Validator>)
            .transpose()
            .map_err(|_| Changed::Source)?;
        for hop in 0..=10 {
            let source = blake3::hash(url.as_str().as_bytes()).to_hex().to_string();
            let resume = old.as_ref().filter(|v| {
                offset > 0 && v.source == source && offset < v.length && strong(&v.etag)
            });
            let mut req = client.get(url.clone()).header(ACCEPT_ENCODING, "identity");
            for name in [
                "User-Agent",
                "Accept",
                "Accept-Language",
                "Referer",
                "Origin",
            ] {
                if let Some(value) = self.headers[name].as_str()
                    && (hop == 0 || !matches!(name, "Referer" | "Origin"))
                {
                    req = req.header(name, value)
                }
            }
            if let Some(v) = resume {
                req = req
                    .header(RANGE, format!("bytes={offset}-{}", v.length - 1))
                    .header(IF_MATCH, &v.etag);
            }
            let r = req.send().await.map_err(|e| e.without_url())?;
            if matches!(r.status().as_u16(), 412 | 416) {
                return Err(Changed::Source.into());
            }
            let r = match reply(r)? {
                Reply::Redirect(next) => {
                    url = next;
                    continue;
                }
                Reply::Limited(_) => {
                    anyhow::bail!("Media site rate limited the request. Try again later")
                }
                Reply::Response(r) => r,
            };
            status(&r)?;
            let mime = header(&r, CONTENT_TYPE)
                .unwrap_or_default()
                .to_ascii_lowercase();
            ensure!(
                !mime.starts_with("text/")
                    && !mime.starts_with("application/json")
                    && !mime.contains("mpegurl"),
                "Expected a media stream"
            );
            if let Some(v) = resume {
                ensure!(
                    r.status() == StatusCode::PARTIAL_CONTENT
                        && header(&r, ETAG) == Some(v.etag.as_str())
                        && header(&r, CONTENT_RANGE).and_then(|s| content_range(
                            s,
                            &(offset..v.length)
                        )
                        .ok())
                            == Some(v.length)
                        && r.content_length()
                            .is_none_or(|len| len == v.length - offset),
                    Changed::Source
                );
                return Ok((r, offset, Some(v.length)));
            }
            ensure!(
                r.status() == StatusCode::OK,
                "Expected a complete media stream"
            );
            if let Some(v) = &old
                && offset > 0
                && v.source == source
            {
                ensure!(
                    header(&r, ETAG) == Some(v.etag.as_str())
                        && r.content_length() == Some(v.length),
                    Changed::Source
                )
            }
            // After a URL change, replay must verify the prefix before a new
            // validator can ever authorize a ranged request.
            if offset > 0 && old.as_ref().is_some_and(|v| v.source != source) {
                *validator = None;
            }
            if offset == 0 {
                *validator = if let (Some(tag), Some(length)) =
                    (header(&r, ETAG).filter(|s| strong(s)), r.content_length())
                {
                    Some(serde_json::to_string(&Validator {
                        source,
                        etag: tag.into(),
                        length,
                    })?)
                } else {
                    None
                };
            }
            let length = r.content_length();
            return Ok((r, 0, length));
        }
        anyhow::bail!("Too many media redirects")
    }
}

#[cfg(test)]
mod tests {
    use std::io::{
        BufRead,
        BufReader,
        Write,
    };
    use std::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn chunked_range_must_end_at_the_validated_length() {
        for body in ["a", "ab", "abc"] {
            let socket = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/clip", socket.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let (mut client, _) = socket.accept().unwrap();
                for line in BufReader::new(&client).lines() {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                write!(client,"HTTP/1.1 206 Partial Content\r\nConnection: close\r\nETag: \"test\"\r\nContent-Range: bytes 3-4/5\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",body.len()).unwrap();
            });
            let mut validator = Some(
                serde_json::to_string(&Validator {
                    source: blake3::hash(url.as_bytes()).to_hex().to_string(),
                    etag: "\"test\"".into(),
                    length: 5,
                })
                .unwrap(),
            );
            let (_tx, stop) = watch::channel(false);
            let result = tokio::task::spawn_blocking(move || {
                Track {
                    url: &url,
                    headers: &serde_json::Value::Null,
                }
                .transfer(3, &mut validator, &stop, |pos, data| {
                    ensure!(pos + data.len() as u64 <= 5, "Out of bounds");
                    Ok(())
                })
            })
            .await
            .unwrap();
            server.join().unwrap();
            assert_eq!(result.is_ok(), body.len() == 2);
            if let Err(e) = result {
                assert!(e.is::<Changed>());
            }
        }
    }
}
