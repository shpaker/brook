//! Resolve a show once, then poll the publisher's RSS directly.
use std::collections::HashSet;
use std::time::Duration;

use anyhow::{
    Context,
    Result,
    ensure,
};
use chrono::DateTime;
use quick_xml::events::{
    BytesStart,
    Event,
};
use quick_xml::{
    Reader,
    XmlVersion,
};
use reqwest::Client;
use serde::Deserialize;
use url::Url;

use super::{
    Episode,
    Feed,
};
use crate::http;

fn lookup_url(url: &Url) -> Result<Option<Url>> {
    if url.domain() != Some("podcasts.apple.com") {
        return Ok(None);
    }
    let id = url
        .path_segments()
        .and_then(|mut segments| segments.rfind(|s| !s.is_empty()))
        .and_then(|s| s.strip_prefix("id"))
        .filter(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        .context("Enter an Apple Podcasts show link")?;
    let mut lookup = Url::parse("https://itunes.apple.com/lookup")?;
    lookup
        .query_pairs_mut()
        .append_pair("id", id)
        .append_pair("entity", "podcast");
    if let Some(country) = url.path_segments().and_then(|mut path| path.next())
        && country.len() == 2
        && country.bytes().all(|c| c.is_ascii_alphabetic())
    {
        lookup.query_pairs_mut().append_pair("country", country);
    }
    Ok(Some(lookup))
}

fn apple_feed(body: &[u8]) -> Result<Url> {
    #[derive(Deserialize)]
    struct Lookup {
        results: Vec<Show>,
    }
    #[derive(Deserialize)]
    struct Show {
        #[serde(rename = "feedUrl")]
        feed: Option<String>,
    }
    let response: Lookup =
        serde_json::from_slice(body).context("Invalid Apple Podcasts response")?;
    let url = response
        .results
        .into_iter()
        .find_map(|s| s.feed)
        .context("No public RSS feed available for this Apple Podcasts show")?;
    let url = http::parse_url(&url)?;
    http::podcast_target(None, &url)?;
    Ok(url)
}

pub(crate) async fn fetch(client: &Client, input: &str) -> Result<Feed> {
    let (url, body) = tokio::time::timeout(Duration::from_secs(45), async {
        let mut url = http::parse_url(input)?;
        if let Some(lookup) = lookup_url(&url)? {
            url = apple_feed(&http::podcast_document(client, lookup, None, 1 << 20).await?)?;
        }
        let bytes = http::podcast_document(client, url.clone(), Some(input), 16 << 20).await?;
        Ok::<_, anyhow::Error>((url, bytes))
    })
    .await
    .context("Podcast request timed out")??;
    tokio::task::spawn_blocking(move || parse(&body, url)).await?
}

fn attr(start: &BytesStart<'_>, name: &str) -> Result<Option<String>> {
    start
        .try_get_attribute(name)?
        .map(|a| {
            Ok(
                a.decoded_and_normalized_value(XmlVersion::Implicit1_0, start.decoder())?
                    .into_owned(),
            )
        })
        .transpose()
}
fn audio_extension(url: &Url, mime: &str) -> Option<&'static str> {
    match mime.split(';').next()?.trim().to_ascii_lowercase().as_str() {
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "m4a",
        "audio/aac" | "audio/aacp" => "aac",
        "audio/ogg" | "application/ogg" => "ogg",
        "audio/opus" => "opus",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/webm" => "webm",
        "" | "application/octet-stream" => {
            return ["mp3", "m4a", "aac", "flac", "opus", "ogg", "wav", "webm"]
                .into_iter()
                .find(|&ext| {
                    url.path()
                        .rsplit_once('.')
                        .is_some_and(|(_, s)| s.eq_ignore_ascii_case(ext))
                });
        }
        _ => return None,
    }
    .into()
}

#[derive(Default)]
struct Item {
    title: String,
    guid: String,
    enclosure: Option<(Url, &'static str)>,
    published: Option<i64>,
    description: String,
    duration: String,
}
impl Item {
    fn episode(self) -> Option<Episode> {
        let (url, extension) = self.enclosure?;
        let key = if self.guid.is_empty() {
            url.to_string()
        } else {
            self.guid
        };
        let title = if self.title.is_empty() {
            "Untitled episode".to_owned()
        } else {
            self.title
        };
        Some(Episode {
            key,
            title,
            url: url.into(),
            extension: extension.into(),
            published: self.published,
            duration: self.duration,
            description: self.description,
            download: None,
            manual: false,
        })
    }
}

// RSS descriptions frequently contain HTML in CDATA. Only display plain text.
fn plain(raw: &str) -> String {
    let mut text = String::new();
    let mut tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => tag = true,
            '>' if tag => {
                tag = false;
                text.push(' ')
            }
            _ if !tag => text.push(ch),
            _ => {}
        }
        if text.len() >= 8192 {
            break;
        }
    }
    let text = quick_xml::escape::unescape(&text).unwrap_or_else(|_| text.as_str().into());
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn path<'a>(stack: &'a [BytesStart<'_>]) -> Vec<&'a [u8]> {
    stack.iter().map(|tag| tag.name().into_inner()).collect()
}

fn parse(body: &[u8], url: Url) -> Result<Feed> {
    let mut xml = Reader::from_reader(body);
    xml.config_mut().expand_empty_elements = true;
    let mut stack = Vec::new();
    let mut feed = Feed {
        url: url.to_string(),
        title: String::new(),
        artwork: None,
        episodes: vec![],
    };
    let mut keys = HashSet::new();
    let mut urls = HashSet::new();
    let mut item = Item::default();
    let mut text = String::new();
    let mut channel = false;
    loop {
        match xml.read_event().context("Malformed RSS feed")? {
            Event::Start(s) => {
                ensure!(stack.len() < 64, "RSS nesting too deep");
                stack.push(s);
                let s = stack.last().unwrap();
                text.clear();
                match path(&stack).as_slice() {
                    [b"rss"] => ensure!(!channel, "Multiple RSS documents"),
                    [_] => anyhow::bail!("Expected an RSS podcast feed"),
                    [_, b"channel"] => {
                        ensure!(!channel, "Multiple RSS channels");
                        channel = true
                    }
                    [_, b"channel", b"itunes:image"] => {
                        feed.artwork = attr(s, "href")?
                            .and_then(|s| http::parse_url(&s).ok())
                            .map(Into::into)
                    }
                    [_, b"channel", b"item", b"enclosure"] if item.enclosure.is_none() => {
                        let mime = attr(s, "type")?.unwrap_or_default();
                        if let Some(link) = attr(s, "url")?.and_then(|u| http::parse_url(&u).ok())
                            && http::podcast_target(Some(&feed.url), &link).is_ok()
                            && let Some(ext) = audio_extension(&link, &mime)
                        {
                            item.enclosure = Some((link, ext));
                        }
                    }
                    _ => {}
                }
            }
            Event::Text(t) => text.push_str(&t.decode()?),
            Event::CData(t) => text.push_str(&t.decode()?),
            Event::GeneralRef(r) => {
                if let Some(ch) = r.resolve_char_ref()? {
                    text.push(ch)
                } else {
                    text.push_str(
                        quick_xml::escape::resolve_predefined_entity(&r.decode()?)
                            .context("Unknown XML entity")?,
                    )
                }
            }
            Event::DocType(_) => anyhow::bail!("RSS document types are not supported"),
            Event::End(_) => {
                let value = text.trim();
                match path(&stack).as_slice() {
                    [_, b"channel", b"title"] => feed.title = value.chars().take(512).collect(),
                    [_, b"channel", b"image", b"url"] if feed.artwork.is_none() => {
                        feed.artwork = http::parse_url(value).ok().map(Into::into)
                    }
                    [_, b"channel", b"item", field] => match *field {
                        b"title" => item.title = value.chars().take(512).collect(),
                        b"guid" => item.guid = value.to_owned(),
                        b"pubDate" => {
                            item.published = DateTime::parse_from_rfc2822(value)
                                .or_else(|_| DateTime::parse_from_rfc3339(value))
                                .ok()
                                .map(|d| d.timestamp())
                        }
                        b"description" => item.description = plain(value),
                        b"itunes:summary" | b"content:encoded" if item.description.is_empty() => {
                            item.description = plain(value)
                        }
                        b"itunes:duration" => item.duration = value.chars().take(32).collect(),
                        _ => {}
                    },
                    [_, b"channel", b"item"] => {
                        if let Some(e) = std::mem::take(&mut item).episode()
                            && keys.insert(e.key.clone())
                            && urls.insert(e.url.clone())
                        {
                            ensure!(feed.episodes.len() < 10000, "Too many podcast episodes");
                            feed.episodes.push(e);
                        }
                    }
                    _ => {}
                }
                stack.pop();
                text.clear();
            }
            Event::Eof => break,
            _ => {}
        }
    }
    ensure!(
        stack.is_empty() && channel && !feed.title.is_empty(),
        "Invalid RSS podcast channel"
    );
    ensure!(
        !feed.episodes.is_empty(),
        "No audio enclosures found in this podcast"
    );
    feed.episodes
        .sort_by_key(|e| std::cmp::Reverse(e.published));
    Ok(feed)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn apple_links_resolve_only_to_public_publisher_feeds() {
        let url =
            http::parse_url("https://podcasts.apple.com/gb/podcast/test/id12345?i=678").unwrap();
        assert_eq!(
            lookup_url(&url).unwrap().unwrap().as_str(),
            "https://itunes.apple.com/lookup?id=12345&entity=podcast&country=gb"
        );
        assert!(
            lookup_url(&http::parse_url("https://podcasts.apple.com/podcast/idhello").unwrap())
                .is_err()
        );
        assert!(apple_feed(br#"{"results":[{"collectionName":"No RSS"}]}"#).is_err());
        assert!(apple_feed(br#"{"results":[{"feedUrl":"http://127.0.0.1/"}]}"#).is_err());
        let rss =
            apple_feed(br#"{"results":[{"feedUrl":"https://radio.example/episodes#title"}]}"#)
                .unwrap();
        assert_eq!(rss.as_str(), "https://radio.example/episodes");
        assert!(lookup_url(&rss).unwrap().is_none());
    }

    fn sample(input: &str) -> Result<Feed> {
        parse(
            input.as_bytes(),
            http::parse_url("https://example.org/feed")?,
        )
    }
    #[test]
    fn sorted_audio_items_extract_metadata_and_stable_keys() {
        let feed = sample(
            r#"<rss xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd"><channel>
          <title>Radio &amp; &#x041C;ир</title><itunes:image href="https://example.org/art.jpg"/>
          <item><guid>first</guid><pubDate>Sun, 01 Jan 2023 10:00:00 GMT</pubDate>
          <enclosure url="https://example.org/1.mp3" type="audio/mpeg"/></item>
          <item><title>Georgia / Iceland</title>
          <description><![CDATA[<p>A &amp; B.</p>]]></description><itunes:duration>24:02</itunes:duration>
          <pubDate>2024-01-02T13:00:00+00:00</pubDate>
          <enclosure url="https://example.org/2?a=1&amp;b=2" type="audio/mp4"/></item>
          <item><guid>first</guid><enclosure url="https://example.org/1-other.mp3"/></item>
          <item><enclosure url="https://example.org/unused" type="text/html"/></item>
          <item><enclosure url="http://127.0.0.1/secret.mp3" type="audio/mpeg"/></item>
        </channel></rss>"#,
        ).unwrap();
        assert_eq!(feed.title, "Radio & Мир");
        assert_eq!(feed.artwork.as_deref(), Some("https://example.org/art.jpg"));
        assert_eq!(feed.episodes.len(), 2);
        let e = &feed.episodes[0];
        assert_eq!(e.filename(), "2024-01-02 - Georgia - Iceland.m4a");
        assert_eq!(e.description, "A & B.");
        assert_eq!(e.duration, "24:02");
        assert_eq!(e.key, "https://example.org/2?a=1&b=2");
        assert_eq!(feed.episodes[1].key, "first");
        let mut reserved = e.clone();
        reserved.published = None;
        reserved.title = "CON".into();
        assert_eq!(reserved.filename(), "Episode.m4a");
        reserved.title = "Ep. 5.2".into();
        assert_eq!(reserved.filename(), "Ep. 5.2.m4a");
    }
    #[test]
    fn malformed_or_unsupported_documents_are_not_subscriptions() {
        for doc in [
            "<html/>",
            "<rss><channel><title>Hi</title></channel></rss>",
            "<rss><channel><item></channel>",
            "<!DOCTYPE rss><rss/>",
            &format!("<rss>{}", "<item>".repeat(1000)),
        ] {
            assert!(sample(doc).is_err());
        }
    }
    #[tokio::test]
    async fn publisher_redirects_cannot_reach_another_local_origin() {
        use wiremock::matchers::method;
        use wiremock::{
            Mock,
            MockServer,
            ResponseTemplate,
        };
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("Location", "http://127.0.0.1:1/private"),
            )
            .mount(&server)
            .await;
        let error = fetch(&http::podcast_client().unwrap(), &server.uri())
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("Unsupported podcast address"),
            "{error}"
        );
    }
}
