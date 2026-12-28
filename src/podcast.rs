//! Subscription settings, episode metadata and retention previews.
mod feed;

use std::path::PathBuf;

pub(crate) use feed::fetch;
use serde::{
    Deserialize,
    Serialize,
};
use uuid::Uuid;

use crate::{
    Downloads,
    Status,
    files,
};

#[derive(Clone, Debug)]
pub enum Action {
    Subscribe {
        url: String,
        initial: Initial,
        options: Overrides,
    },
    Refresh(Option<Uuid>),
    Download {
        show: Uuid,
        key: String,
    },
    Configure {
        show: Uuid,
        options: Overrides,
        confirmed: Vec<Uuid>,
    },
    Defaults {
        options: Options,
        interval_minutes: u32,
        confirmed: Vec<Uuid>,
    },
    Unsubscribe {
        show: Uuid,
        delete: Vec<Uuid>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Initial {
    None,
    Latest(u32),
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Options {
    pub auto: bool,
    /// None means unlimited storage.
    pub keep: Option<u32>,
}
impl Options {
    pub(crate) fn reduces(self, previous: Self) -> bool {
        self.keep
            .is_some_and(|n| previous.keep.is_none_or(|old| n < old))
    }
}
impl Default for Options {
    fn default() -> Self {
        Self {
            auto: true,
            keep: Some(5),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overrides {
    pub auto: Option<bool>,
    /// An absent field inherits the default. Explicit null means unlimited.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "explicit_limit"
    )]
    pub keep: Option<Option<u32>>,
}
fn explicit_limit<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<u32>>, D::Error> {
    Option::deserialize(d).map(Some)
}
impl Overrides {
    pub fn resolve(self, defaults: Options) -> Options {
        Options {
            auto: self.auto.unwrap_or(defaults.auto),
            keep: self.keep.unwrap_or(defaults.keep),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Episode {
    pub key: String,
    pub title: String,
    pub url: String,
    pub extension: String,
    pub published: Option<i64>,
    pub description: String,
    pub duration: String,
    pub download: Option<Uuid>,
    pub manual: bool,
}
impl Episode {
    pub(crate) fn filename(&self) -> String {
        let date = self
            .published
            .and_then(|ts| chrono::DateTime::from_timestamp(ts, 0))
            .map(|dt| dt.format("%Y-%m-%d - ").to_string())
            .unwrap_or_default();
        let title = self.title.replace(['/', '\\'], "-");
        let title = &title[..title.floor_char_boundary(175)];
        let name = files::safe_name(&format!("{date}{title}.{}", self.extension));
        if name == "download" {
            format!("Episode.{}", self.extension)
        } else {
            name
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Show {
    pub id: Uuid,
    pub url: String,
    pub title: String,
    pub artwork: Option<String>,
    /// Newest first. A successful download outside the retained set can be pruned.
    pub episodes: Vec<Episode>,
    pub options: Overrides,
    #[serde(skip)]
    pub refreshing: bool,
    #[serde(skip)]
    pub error: Option<String>,
    pub folder: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Library {
    pub shows: Vec<Show>,
    pub defaults: Options,
    pub interval_minutes: u32,
}
impl Default for Library {
    fn default() -> Self {
        Self {
            shows: Vec::new(),
            defaults: Options::default(),
            interval_minutes: 60,
        }
    }
}
impl Show {
    pub(crate) fn excess(&self, opts: Options, downloads: &Downloads) -> Vec<Uuid> {
        let Some(limit) = opts.keep else {
            return Vec::new();
        };
        self.episodes
            .iter()
            .filter(|e| !e.manual)
            .filter_map(|e| e.download)
            .filter(|&id| {
                downloads.position(id).is_some_and(|i| {
                    let d = &downloads[i];
                    d.podcast == Some(self.id)
                        && d.status == Status::Completed
                        && !d.missing
                        && !d.inaccessible
                        && !d.unsaved
                })
            })
            .skip(limit as usize)
            .collect()
    }
}
impl Library {
    /// Preview only the files affected by this specific change. The manager
    /// rechecks this set before accepting a destructive command.
    pub fn removals(&self, action: &Action, downloads: &Downloads) -> Vec<Uuid> {
        let mut ids = Vec::new();
        for s in &self.shows {
            let previous = s.options.resolve(self.defaults);
            let next = match *action {
                Action::Configure { show, options, .. } if s.id == show => {
                    options.resolve(self.defaults)
                }
                Action::Defaults { options, .. } => s.options.resolve(options),
                Action::Unsubscribe { show, .. } if s.id == show => {
                    ids.extend(s.excess(
                        Options {
                            auto: false,
                            keep: Some(0),
                        },
                        downloads,
                    ));
                    continue;
                }
                _ => continue,
            };
            if next.reduces(previous) {
                ids.extend(s.excess(next, downloads));
            }
        }
        ids
    }
}

#[derive(Debug)]
pub(crate) struct Feed {
    pub url: String,
    pub title: String,
    pub artwork: Option<String>,
    pub episodes: Vec<Episode>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overrides_preserve_inherited_and_unlimited_storage() {
        for keep in [None, Some(None), Some(Some(3))] {
            let opts = Overrides {
                auto: Some(false),
                keep,
            };
            assert_eq!(
                opts,
                serde_json::from_slice(&serde_json::to_vec(&opts).unwrap()).unwrap()
            );
        }
    }
}
