//! The Controller's settings side: playback settings kept in the database and applied to
//! the device, the output devices Settings offers, and updating Hush.

use model::Playback;
use tokio::task::{JoinError, JoinHandle};

use super::Controller;
use crate::{update, view::Update};

/// Where updating Hush stands.
#[derive(Debug, Default)]
pub(super) struct Updater {
    /// Looks for a newer release and installs it; its version, if it found one.
    pub(super) task: Option<JoinHandle<anyhow::Result<Option<Box<str>>>>>,
    /// Whether the user asked for the running check, so its outcome is shown.
    asked: bool,
    /// Whether a newer release is installed and waits for a restart.
    installed: bool,
    /// Whether Hush starts again once it stops, to run the installed release.
    pub(super) restart: bool,
}

impl Controller {
    /// Applies `playback` to the device and keeps it.
    pub(super) async fn set_playback(&mut self, playback: Playback) -> Result<(), store::Error> {
        if let Some(device) = &self.device {
            device.apply(&playback);
        }
        self.store.save_playback(&playback).await?;
        self.playback = playback;
        Ok(())
    }

    /// Lists the output devices on the settings page, in the background.
    pub(super) fn list_outputs(&self) {
        let view = self.view.clone();
        let chosen = self.playback.output.clone();
        tokio::spawn(async move {
            match tokio::task::spawn_blocking(playback::output_devices).await {
                Ok(devices) => view.outputs(devices, chosen),
                Err(error) => tracing::warn!(%error, "output devices not listed"),
            }
        });
    }

    /// Stops Hush and starts it again, to run an installed update.
    pub(super) fn restart(&mut self) {
        self.updater.restart = true;
        self.view.quit();
    }

    /// Installs the newest release when it is newer than this Hush, in the background.
    /// Only a check the user `asked` for says when there is nothing newer or it failed. A
    /// development build looks only when asked, so it is not swapped for a release.
    pub(super) fn update(&mut self, asked: bool) {
        if self.updater.installed || !asked && cfg!(debug_assertions) {
            return;
        }
        if asked {
            self.updater.asked = true;
            self.view.update_state(Update::Checking);
        }
        if self.updater.task.is_some() {
            return;
        }
        let view = self.view.clone();
        let http = self.http.clone();
        self.updater.task = Some(tokio::spawn(async move {
            let Some(release) = update::newer(&http).await? else {
                return Ok(None);
            };
            view.update_state(Update::Downloading(release.version.clone()));
            update::install(&http, &release).await?;
            Ok(Some(release.version))
        }));
    }

    /// Shows how the update check went.
    pub(super) fn update_done(
        &mut self,
        joined: Result<anyhow::Result<Option<Box<str>>>, JoinError>,
    ) {
        self.updater.task = None;
        let asked = std::mem::take(&mut self.updater.asked);
        let state = match joined.map_err(anyhow::Error::from).flatten() {
            Ok(Some(version)) => {
                tracing::info!(%version, "update installed");
                self.updater.installed = true;
                Update::Ready(version)
            }
            Ok(None) if asked => Update::Latest,
            Ok(None) => Update::Idle,
            Err(error) => {
                tracing::warn!(error = format!("{error:#}"), "update failed");
                if asked { Update::Failed } else { Update::Idle }
            }
        };
        self.view.update_state(state);
    }
}
