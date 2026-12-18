//! The Controller's list edits: adding songs to and removing them from Liked Songs and the
//! playlists the user may change, in Spotify first and then in the database.

use catalog::Library;
use model::{Entity, Event, List, SpotifyId};
use tokio_util::sync::CancellationToken;

use super::{Controller, library::report};

impl Controller {
    /// Shows whether Liked Songs and each playlist the user may change hold the track with
    /// key `track`, for its menu.
    pub(super) fn track_menu(&self, track: u32) {
        let Some(editable) = self.editable.clone() else {
            return;
        };
        let store = self.store.clone();
        let view = self.view.clone();
        tokio::spawn(async move {
            let lists = std::iter::once(List::LikedSongs)
                .chain(editable.into_iter().map(List::Playlist))
                .collect();
            report(store.holds(track, lists).await.map(|mut holds| {
                let liked = !holds.is_empty() && holds.remove(0);
                view.holding(track, liked, holds);
            }));
        });
    }

    /// Adds the track with key `track` to `list`, Liked Songs or a playlist, unless the
    /// list holds it already, or with `false` removes every occurrence of it.
    pub(super) async fn edit_list(
        &self,
        list: List,
        track: u32,
        add: bool,
    ) -> Result<(), store::Error> {
        let Some(library) = &self.library else {
            tracing::info!("changing a list needs the Web API");
            return Ok(());
        };
        if add && self.store.holds(track, vec![list]).await?.contains(&true) {
            tracing::info!(?list, track, "the list holds the track already");
            return Ok(());
        }
        let Some(track_id) = self.store.id(Entity::Track, track).await? else {
            tracing::warn!(track, "no such track to add or remove");
            return Ok(());
        };
        let playlist = match list {
            List::LikedSongs => None,
            List::Playlist(key) => {
                let Some(id) = self.store.id(Entity::Playlist, key).await? else {
                    tracing::warn!(key, "no such playlist to change");
                    return Ok(());
                };
                Some(id)
            }
            List::SavedAlbums
            | List::Playlists
            | List::Album(_)
            | List::ArtistTop(_)
            | List::ArtistAlbums(_) => {
                tracing::warn!(?list, "only Liked Songs and playlists take songs");
                return Ok(());
            }
        };
        let library = library.clone();
        tokio::spawn(async move {
            match edit(&library, list, playlist, (track, track_id), add).await {
                // Fails only once the Controller stopped, and then nothing shows the list.
                Ok(()) => drop(library.events.send(Event::ListChanged(list)).await),
                Err(error) => tracing::error!(%error, ?list, add, "list not changed"),
            }
        });
        Ok(())
    }
}

/// Makes the edit in Spotify, then in the database. A song added to Liked Songs comes in
/// through a sync, which learns when Spotify says it was added; sync tells stored songs
/// apart by that time.
async fn edit(
    library: &Library,
    list: List,
    playlist: Option<SpotifyId>,
    (track, track_id): (u32, SpotifyId),
    add: bool,
) -> Result<(), catalog::Error> {
    let cancel = CancellationToken::new();
    if let Some(playlist) = playlist {
        let snapshot = (library.gateway)
            .edit_playlist(playlist, track_id, add, cancel)
            .await?;
        library.store.edit_list(list, track, add, snapshot).await?;
    } else {
        library.gateway.like(track_id, add, cancel.clone()).await?;
        if add {
            catalog::sync_liked(library, &cancel).await?;
        } else {
            library.store.edit_list(list, track, false, None).await?;
        }
    }
    Ok(())
}
