use std::fs::{
    self,
    File,
};
use std::io::ErrorKind;
use std::path::{
    Path,
    PathBuf,
};

use anyhow::{
    Context,
    Result,
    ensure,
};
use directories::ProjectDirs;

pub(super) fn profile() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("BROOK_APP_DIR").filter(|p| !p.is_empty()) {
        return Ok(dir.into());
    }
    Ok(ProjectDirs::from("", "", "brook")
        .context("No profile")?
        .data_dir()
        .to_owned())
}

#[derive(Clone, Copy)]
pub(super) enum Preference {
    AutomaticUpdates,
    DownloadNotifications,
}

impl Preference {
    fn marker(self, profile: &Path) -> PathBuf {
        profile.join(match self {
            Self::AutomaticUpdates => "automatic-updates-off",
            Self::DownloadNotifications => "download-notifications-off",
        })
    }

    pub fn enabled(self) -> bool {
        profile().is_ok_and(|profile| self.enabled_in(&profile))
    }

    pub fn set_enabled(self, enabled: bool) -> Result<()> {
        self.set_enabled_in(&profile()?, enabled)
    }

    fn enabled_in(self, profile: &Path) -> bool {
        self.marker(profile)
            .symlink_metadata()
            .is_err_and(|e| e.kind() == ErrorKind::NotFound)
    }

    fn set_enabled_in(self, profile: &Path, enabled: bool) -> Result<()> {
        let path = self.marker(profile);
        if enabled {
            let metadata = path.symlink_metadata()?;
            ensure!(
                metadata.is_file() && metadata.len() == 0,
                "Invalid preference"
            );
            fs::remove_file(path)?;
        } else {
            File::create_new(path)?.sync_all()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_preference_is_independent_of_updates() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let profile = dir.path();
        let notifications = Preference::DownloadNotifications;
        let updates = Preference::AutomaticUpdates;
        assert!(notifications.enabled_in(profile));
        assert!(updates.enabled_in(profile));

        updates.set_enabled_in(profile, false)?;
        assert!(notifications.enabled_in(profile));
        assert!(!updates.enabled_in(profile));

        notifications.set_enabled_in(profile, false)?;
        assert!(!notifications.enabled_in(profile));
        assert!(!updates.enabled_in(profile));
        assert!(profile.join("download-notifications-off").is_file());

        notifications.set_enabled_in(profile, true)?;
        assert!(notifications.enabled_in(profile));
        assert!(!updates.enabled_in(profile));
        Ok(())
    }

    #[test]
    fn invalid_notification_marker_is_preserved() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let profile = dir.path();
        let notifications = Preference::DownloadNotifications;
        let marker = notifications.marker(profile);
        fs::write(&marker, "keep")?;

        assert!(!notifications.enabled_in(profile));
        assert!(notifications.set_enabled_in(profile, true).is_err());
        assert!(notifications.set_enabled_in(profile, false).is_err());
        assert_eq!(fs::read(&marker)?, b"keep");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn notification_marker_symlink_is_preserved() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let profile = dir.path();
        let notifications = Preference::DownloadNotifications;
        let marker = notifications.marker(profile);
        let target = profile.join("keep");
        File::create_new(&target)?;
        std::os::unix::fs::symlink(&target, &marker)?;

        assert!(!notifications.enabled_in(profile));
        assert!(notifications.set_enabled_in(profile, true).is_err());
        assert!(notifications.set_enabled_in(profile, false).is_err());
        assert_eq!(fs::read_link(&marker)?, target);
        assert!(target.is_file());
        Ok(())
    }
}
