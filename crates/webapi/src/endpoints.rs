use std::time::Duration;

use model::{
    Entity, SpotifyId,
    web::{Devices, History, Player, Profile, Queue, Search, Snapshot},
};
use serde::{Serialize, de::IgnoredAny};
use tokio_util::sync::CancellationToken;

use crate::{ApiGateway, Error, Lane, Method};

const DAY: Duration = Duration::from_hours(24);
/// Search results per type and request, the most Spotify allows dev-mode apps.
const SEARCH_PAGE: u32 = 10;

/// How long a response stays fresh, by endpoint. Responses of other endpoints are not
/// cached: library lists sync incrementally and search has its own cache.
const TTL: [(&str, Duration); 6] = [
    ("/me", DAY),
    ("/me/following", DAY),
    ("/me/top/artists", DAY),
    ("/me/top/tracks", DAY),
    ("/me/player/recently-played", Duration::from_mins(5)),
    ("/artists/{id}/albums", DAY),
];

impl ApiGateway {
    /// The signed-in user's profile.
    pub async fn me(&self, lane: Lane, cancel: CancellationToken) -> Result<Profile, Error> {
        self.get("/me", lane, cancel).await
    }

    /// Spotify's catalog entries matching `query`: a page of each of `types`, from `offset`.
    pub async fn search(
        &self,
        query: &str,
        types: &[Entity],
        offset: u32,
        cancel: CancellationToken,
    ) -> Result<Search, Error> {
        let types: Vec<&str> = (types.iter())
            .map(|entity| match entity {
                Entity::Track => "track",
                Entity::Album => "album",
                Entity::Artist => "artist",
                Entity::Playlist => "playlist",
            })
            .collect();
        let path = format!(
            "/search?q={}&type={}&limit={SEARCH_PAGE}&offset={offset}",
            encode(query),
            types.join(",")
        );
        self.get(&path, Lane::P1, cancel).await
    }
}

/// A transport control for the active Spotify Connect device.
#[derive(Debug, Clone, Copy)]
pub enum Control {
    Play,
    Pause,
    Next,
    Previous,
    /// Jump to this position, in milliseconds.
    Seek(u32),
    /// Set the volume, in percent.
    Volume(u8),
    /// Turn shuffle on, or with `false` off.
    Shuffle(bool),
}

/// The body of a playback transfer.
#[derive(Serialize)]
struct Transfer<'a> {
    device_ids: [&'a str; 1],
    play: bool,
}

impl ApiGateway {
    /// The user's Spotify Connect devices.
    pub async fn devices(&self, cancel: CancellationToken) -> Result<Devices, Error> {
        self.get("/me/player/devices", Lane::P1, cancel).await
    }

    /// The last 50 tracks the user played, on any device; Spotify keeps no more.
    pub async fn recently_played(&self, cancel: CancellationToken) -> Result<History, Error> {
        self.get("/me/player/recently-played?limit=50", Lane::P1, cancel)
            .await
    }

    /// What plays on the active device; `None` when no device is active.
    pub async fn player(&self, cancel: CancellationToken) -> Result<Option<Player>, Error> {
        self.get("/me/player", Lane::P1, cancel).await
    }

    /// What plays next on the active device; `None` when no device is active.
    pub async fn queue(&self, cancel: CancellationToken) -> Result<Option<Queue>, Error> {
        self.get("/me/player/queue", Lane::P1, cancel).await
    }

    /// Adds the track with ID `id` to the end of the active device's queue.
    pub async fn add_to_queue(
        &self,
        id: SpotifyId,
        cancel: CancellationToken,
    ) -> Result<(), Error> {
        let path = format!("/me/player/queue?uri={}", encode(&track_uri(id)));
        self.write(Method::Post, &path, None, cancel).await
    }

    /// Moves playback to the device with ID `device`, playing there when `play` is set and
    /// paused otherwise.
    pub async fn transfer(
        &self,
        device: &str,
        play: bool,
        cancel: CancellationToken,
    ) -> Result<(), Error> {
        let body = serde_json::to_string(&Transfer {
            device_ids: [device],
            play,
        })?;
        self.write(Method::Put, "/me/player", Some(body.into()), cancel)
            .await
    }

    /// Controls the active device.
    pub async fn control(&self, control: Control, cancel: CancellationToken) -> Result<(), Error> {
        let (method, path) = match control {
            Control::Play => (Method::Put, "/me/player/play".to_owned()),
            Control::Pause => (Method::Put, "/me/player/pause".to_owned()),
            Control::Next => (Method::Post, "/me/player/next".to_owned()),
            Control::Previous => (Method::Post, "/me/player/previous".to_owned()),
            Control::Seek(position_ms) => (
                Method::Put,
                format!("/me/player/seek?position_ms={position_ms}"),
            ),
            Control::Volume(percent) => (
                Method::Put,
                format!("/me/player/volume?volume_percent={percent}"),
            ),
            Control::Shuffle(shuffle) => {
                (Method::Put, format!("/me/player/shuffle?state={shuffle}"))
            }
        };
        self.write(method, &path, None, cancel).await
    }

    /// Sends a write the user asked for, whose answer is not needed.
    async fn write(
        &self,
        method: Method,
        path: &str,
        body: Option<Box<str>>,
        cancel: CancellationToken,
    ) -> Result<(), Error> {
        self.send::<IgnoredAny>(method, path, body, Lane::P0, cancel)
            .await
            .map(drop)
    }
}

/// The body that adds tracks to a playlist.
#[derive(Serialize)]
struct Additions<'a> {
    uris: [&'a str; 1],
}

/// The body that removes tracks from a playlist.
#[derive(Serialize)]
struct Removals<'a> {
    items: [Uri<'a>; 1],
}

#[derive(Serialize)]
struct Uri<'a> {
    uri: &'a str,
}

impl ApiGateway {
    /// Adds the track with ID `track` to the end of the playlist with ID `playlist`, or
    /// with `false` removes every occurrence of it, and returns the playlist's new
    /// snapshot.
    pub async fn edit_playlist(
        &self,
        playlist: SpotifyId,
        track: SpotifyId,
        add: bool,
        cancel: CancellationToken,
    ) -> Result<Option<Box<str>>, Error> {
        let uri = track_uri(track);
        let (method, body) = if add {
            (
                Method::Post,
                serde_json::to_string(&Additions { uris: [&uri] })?,
            )
        } else {
            let items = [Uri { uri: &uri }];
            (Method::Delete, serde_json::to_string(&Removals { items })?)
        };
        let path = format!("/playlists/{playlist}/items");
        let snapshot: Option<Snapshot> = self
            .send(method, &path, Some(body.into()), Lane::P0, cancel)
            .await?;
        Ok(snapshot.and_then(|snapshot| snapshot.snapshot_id))
    }

    /// Saves the track with ID `track` to Liked Songs, or with `false` removes it.
    pub async fn like(
        &self,
        track: SpotifyId,
        liked: bool,
        cancel: CancellationToken,
    ) -> Result<(), Error> {
        let method = if liked { Method::Put } else { Method::Delete };
        let path = format!("/me/library?uris={}", encode(&track_uri(track)));
        self.write(method, &path, None, cancel).await
    }
}

/// The URI of the track with ID `id`.
fn track_uri(id: SpotifyId) -> String {
    format!("spotify:track:{id}")
}

/// `text` percent-encoded for a URL query.
fn encode(text: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0xf)]));
        }
    }
    encoded
}

/// The endpoint a request path belongs to: the path without its query, with every Spotify
/// ID replaced by `{id}`.
pub(crate) fn endpoint(path: &str) -> String {
    let path = path.split_once('?').map_or(path, |(path, _)| path);
    let mut endpoint = String::with_capacity(path.len());
    for segment in path.split('/').skip(1) {
        endpoint.push('/');
        endpoint.push_str(if segment.parse::<SpotifyId>().is_ok() {
            "{id}"
        } else {
            segment
        });
    }
    endpoint
}

/// How long the response to a request for `path` stays fresh; zero when it is not cached.
pub(crate) fn ttl(path: &str) -> Duration {
    let endpoint = endpoint(path);
    TTL.iter()
        .find(|(cached, _)| *cached == endpoint)
        .map_or(Duration::ZERO, |&(_, ttl)| ttl)
}
