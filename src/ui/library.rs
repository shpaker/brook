use super::{
    Act,
    Status,
    UniformListScrollHandle,
    Uuid,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Filter {
    #[default]
    Downloads,
    Active,
    Paused,
    Completed,
    Failed,
    Canceled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Section {
    #[default]
    Files,
    Podcasts,
}

impl Filter {
    pub fn includes(self, status: Status) -> bool {
        match self {
            Self::Downloads => true,
            Self::Active => status.busy(),
            Self::Paused => matches!(status, Status::Paused | Status::Interrupted),
            Self::Completed => status == Status::Completed,
            Self::Failed => status == Status::Failed,
            Self::Canceled => status == Status::Canceled,
        }
    }
}

pub(super) struct Library {
    pub section: Section,
    pub inspector: bool,
    pub filter: Filter,
    pub back: Vec<Filter>,
    pub forward: Vec<Filter>,
    pub list: UniformListScrollHandle,
    pub pending_clear: Vec<Uuid>,
}

impl Default for Library {
    fn default() -> Self {
        Self {
            section: Section::Files,
            inspector: true,
            filter: Filter::default(),
            back: Vec::new(),
            forward: Vec::new(),
            list: UniformListScrollHandle::default(),
            pending_clear: Vec::new(),
        }
    }
}

pub(super) fn matches_search(search: &str, name: &str, domain: &str) -> bool {
    search.is_empty()
        || name.to_lowercase().contains(search)
        || domain.to_lowercase().contains(search)
}

impl Library {
    pub fn reveal_status(&mut self, status: Status) {
        if !self.filter.includes(status) {
            self.navigate(Act::Filter(Filter::Downloads));
        }
    }

    pub fn navigate(&mut self, action: Act) {
        let next = match action {
            Act::Filter(filter) if filter != self.filter => {
                self.forward.clear();
                Some(filter)
            }
            Act::Back => self.back.pop(),
            Act::Forward => self.forward.pop(),
            _ => None,
        };
        if let Some(next) = next {
            if action == Act::Back {
                self.forward.push(self.filter);
            } else {
                self.back.push(self.filter);
            }
            self.filter = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revealing_a_result_preserves_matching_filters_and_allows_going_back() {
        let mut library = Library::default();
        library.navigate(Act::Filter(Filter::Completed));
        library.reveal_status(Status::Completed);
        assert_eq!(library.filter, Filter::Completed);
        library.reveal_status(Status::Failed);
        assert_eq!(library.filter, Filter::Downloads);
        library.navigate(Act::Back);
        assert_eq!(library.filter, Filter::Completed);
        assert!(matches_search("file", "File.zip", "example.org"));
        assert!(matches_search("org", "File.zip", "example.org"));
        assert!(!matches_search("other", "File.zip", "example.org"));
    }

    #[test]
    fn each_download_has_one_status_filter() {
        use Status::*;
        for status in [
            Queued,
            Downloading,
            Waiting,
            Pausing,
            Paused,
            Interrupted,
            Completed,
            Failed,
            Canceled,
        ] {
            assert!(Filter::Downloads.includes(status));
            assert_eq!(
                [
                    Filter::Active,
                    Filter::Paused,
                    Filter::Completed,
                    Filter::Failed,
                    Filter::Canceled
                ]
                .iter()
                .filter(|f| f.includes(status))
                .count(),
                1
            );
        }
    }

    #[test]
    fn changing_directions_replaces_forward_history() {
        let mut library = Library::default();
        library.navigate(Act::Filter(Filter::Active));
        library.navigate(Act::Filter(Filter::Active));
        library.navigate(Act::Back);
        assert_eq!(library.filter, Filter::Downloads);
        library.navigate(Act::Forward);
        assert_eq!(library.filter, Filter::Active);
        library.navigate(Act::Back);
        library.navigate(Act::Filter(Filter::Completed));
        library.navigate(Act::Forward);
        assert_eq!(library.filter, Filter::Completed);
    }
}
