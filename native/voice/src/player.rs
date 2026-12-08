use std::{
    collections::{HashMap, VecDeque},
    num::NonZeroU64,
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use discortp::Packet;
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use songbird::{
    Config, ConnectionInfo, CoreEvent, Event, EventContext, EventHandler, TrackEvent,
    driver::{DecodeMode, Driver},
    events::EventData,
    id::{ChannelId, GuildId, UserId},
    input::{File, HttpRequest, Input},
    tracks::{PlayMode, Track, TrackHandle},
};
use tokio::{runtime::Runtime, sync::mpsc, task::JoinHandle, time::timeout};

const PACKET_LIMIT: usize = 250;
const USER_LIMIT: usize = 16;
const MAX_PACKET_BYTES: usize = 4096;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Connect {
        guild: String,
        user: String,
        channel: String,
        endpoint: String,
        session: String,
        token: String,
    },
    Disconnect,
    Play {
        source: String,
        remote: bool,
    },
    Pause,
    Resume,
    Stop,
    Volume {
        volume: f32,
    },
    Status,
    Subscribe {
        user: String,
    },
    Unsubscribe {
        user: String,
    },
    Receive {
        user: String,
        limit: usize,
    },
}

enum Command {
    Connect(u64, ConnectionInfo),
    Disconnect,
    Play(u64, Source),
    Pause(u64),
    Resume(u64),
    Stop(u64),
    Volume(u64, f32),
}

enum Source {
    File(String),
    Url(String),
}

struct PlayerState {
    epoch: u64,
    target: Option<ConnectionInfo>,
    connection: &'static str,
    playback: &'static str,
    error: Option<&'static str>,
    sources: HashMap<u32, u64>,
    listeners: HashMap<u64, Capture>,
    track: u64,
}

impl Default for PlayerState {
    fn default() -> Self {
        Self {
            epoch: 0,
            target: None,
            connection: "disconnected",
            playback: "idle",
            error: None,
            sources: HashMap::new(),
            listeners: HashMap::new(),
            track: 0,
        }
    }
}

#[derive(Default)]
struct Capture {
    packets: VecDeque<OpusPacket>,
    dropped: u64,
}

struct OpusPacket {
    sequence: u16,
    timestamp: u32,
    data: Vec<u8>,
}

pub struct Player {
    state: Arc<Mutex<PlayerState>>,
    commands: mpsc::Sender<Command>,
    task: JoinHandle<()>,
}

impl Drop for Player {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Player {
    pub fn new(runtime: &Runtime, client: Client) -> Self {
        let state = Arc::new(Mutex::new(PlayerState::default()));
        let (commands, incoming) = mpsc::channel(32);
        let task = runtime.spawn(run(incoming, Arc::clone(&state), client));
        Self {
            state,
            commands,
            task,
        }
    }

    fn queue(&self, command: Command) -> Result<(), &'static str> {
        self.commands
            .try_send(command)
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => "voice command queue is full",
                mpsc::error::TrySendError::Closed(_) => "voice worker has stopped",
            })
    }

    pub fn request(&self, request: Request) -> Result<Value, &'static str> {
        let mut state = self.state.lock().map_err(|_| "voice worker failed")?;
        let epoch = state.epoch;
        match request {
            Request::Status => {
                return Ok(
                    json!({"connection":state.connection,"playback":state.playback,"error":state.error}),
                );
            }
            Request::Connect {
                guild,
                user,
                channel,
                endpoint,
                session,
                token,
            } => {
                let info = ConnectionInfo {
                    guild_id: GuildId(snowflake(&guild)?),
                    user_id: UserId(snowflake(&user)?),
                    channel_id: ChannelId(snowflake(&channel)?),
                    endpoint: voice_endpoint(&endpoint)?,
                    session_id: session,
                    token,
                };
                if info.session_id.is_empty() || info.token.is_empty() {
                    return Err("voice session credentials are required");
                }
                if state.target.as_ref() == Some(&info) {
                    return Ok(json!(true));
                }
                let epoch = epoch + 1;
                self.queue(Command::Connect(epoch, info.clone()))?;
                *state = PlayerState {
                    epoch,
                    target: Some(info),
                    connection: "connecting",
                    ..PlayerState::default()
                };
            }
            Request::Disconnect => {
                if state.target.is_none() {
                    return Ok(json!(true));
                }
                self.queue(Command::Disconnect)?;
                *state = PlayerState {
                    epoch: epoch + 1,
                    ..PlayerState::default()
                };
            }
            Request::Play { source, remote } => {
                if state.connection != "ready" {
                    return Err("voice connection is not ready");
                }
                if source.is_empty() {
                    return Err("audio source is required");
                }
                let source = if remote {
                    let url = Url::parse(&source).map_err(|_| "invalid audio URL")?;
                    if !matches!(url.scheme(), "http" | "https") {
                        return Err("audio URL must use HTTP or HTTPS");
                    }
                    Source::Url(url.into())
                } else {
                    Source::File(source)
                };
                self.queue(Command::Play(epoch, source))?;
                state.playback = "loading";
            }
            Request::Pause => self.queue(Command::Pause(epoch))?,
            Request::Resume => self.queue(Command::Resume(epoch))?,
            Request::Stop => self.queue(Command::Stop(epoch))?,
            Request::Volume { volume } => {
                if !(0.0..=5.0).contains(&volume) {
                    return Err("volume must be between 0 and 5");
                }
                self.queue(Command::Volume(epoch, volume))?;
            }
            Request::Subscribe { user } => {
                if state.target.is_none() {
                    return Err("no voice session");
                }
                let user = snowflake(&user)?.get();
                if state.listeners.len() == USER_LIMIT && !state.listeners.contains_key(&user) {
                    return Err("too many voice capture subscriptions");
                }
                state.listeners.entry(user).or_default();
            }
            Request::Unsubscribe { user } => {
                state.listeners.remove(&snowflake(&user)?.get());
            }
            Request::Receive { user, limit } => {
                if !(1..=100).contains(&limit) {
                    return Err("receive limit must be between 1 and 100");
                }
                let capture = state
                    .listeners
                    .get_mut(&snowflake(&user)?.get())
                    .ok_or("user is not subscribed")?;
                let count = limit.min(capture.packets.len());
                let packets: Vec<_> = capture.packets.drain(..count).map(|packet| json!({
                    "sequence":packet.sequence,"timestamp":packet.timestamp,"opus_base64":STANDARD.encode(packet.data),
                })).collect();
                return Ok(
                    json!({"packets":packets,"dropped":std::mem::take(&mut capture.dropped)}),
                );
            }
        }
        Ok(json!(true))
    }
}

fn snowflake(value: &str) -> Result<NonZeroU64, &'static str> {
    if !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("invalid Discord ID");
    }
    value.parse().map_err(|_| "invalid Discord ID")
}

fn voice_endpoint(endpoint: &str) -> Result<String, &'static str> {
    let url = Url::parse(&format!("wss://{endpoint}")).map_err(|_| "invalid voice endpoint")?;
    let host = url.host_str().ok_or("invalid voice endpoint")?;
    if !host.ends_with(".discord.media")
        && !host.ends_with(".discord.gg")
        && !host.ends_with(".discord.com")
    {
        return Err("voice endpoint must be a Discord host");
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err("invalid voice endpoint");
    }
    Ok(url
        .port()
        .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}")))
}

fn set_connection(
    state: &Mutex<PlayerState>,
    epoch: u64,
    connection: &'static str,
    error: Option<&'static str>,
) {
    if let Ok(mut state) = state.lock() {
        if state.epoch == epoch {
            state.connection = connection;
            state.error = error;
            if connection != "ready" {
                state.sources.clear();
            }
        }
    }
}

fn set_playback(
    state: &Mutex<PlayerState>,
    epoch: u64,
    track: u64,
    playback: &'static str,
    error: Option<&'static str>,
) {
    if let Ok(mut state) = state.lock() {
        if state.epoch == epoch && state.track == track {
            state.playback = playback;
            state.error = error;
        }
    }
}

async fn run(
    mut incoming: mpsc::Receiver<Command>,
    state: Arc<Mutex<PlayerState>>,
    client: Client,
) {
    let config = Config::default()
        .decode_mode(DecodeMode::Decrypt)
        .driver_timeout(Some(Duration::from_secs(12)));
    let mut driver = Driver::new(config);
    let mut track: Option<TrackHandle> = None;
    let mut track_id = 0;
    while let Some(command) = incoming.recv().await {
        match command {
            Command::Connect(epoch, info) => {
                if !current(&state, epoch) {
                    continue;
                }
                driver.leave();
                driver.stop();
                driver.remove_all_global_events();
                track = None;
                for event in [
                    CoreEvent::DriverConnect,
                    CoreEvent::DriverReconnect,
                    CoreEvent::DriverDisconnect,
                    CoreEvent::SpeakingStateUpdate,
                    CoreEvent::ClientDisconnect,
                    CoreEvent::VoiceTick,
                ] {
                    driver.add_global_event(
                        Event::Core(event),
                        VoiceEvents {
                            state: Arc::clone(&state),
                            epoch,
                        },
                    );
                }
                let connect = driver.connect(info);
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    match timeout(Duration::from_secs(45), connect).await {
                        Ok(Ok(())) => set_connection(&state, epoch, "ready", None),
                        _ => {
                            set_connection(&state, epoch, "error", Some("voice connection failed"))
                        }
                    }
                });
            }
            Command::Disconnect => {
                driver.leave();
                driver.stop();
                track = None;
            }
            Command::Play(epoch, source) if current(&state, epoch) => {
                let input: Input = match source {
                    Source::File(path) => File::new(path).into(),
                    Source::Url(url) => HttpRequest::new(client.clone(), url).into(),
                };
                track_id += 1;
                if let Ok(mut state) = state.lock() {
                    if state.epoch != epoch {
                        continue;
                    }
                    state.track = track_id;
                    state.playback = "loading";
                    state.error = None;
                }
                let mut next = Track::new(input);
                for event in [
                    TrackEvent::Playable,
                    TrackEvent::Play,
                    TrackEvent::Pause,
                    TrackEvent::End,
                    TrackEvent::Error,
                ] {
                    next.events.add_event(
                        EventData::new(
                            Event::Track(event),
                            PlaybackEvents {
                                state: Arc::clone(&state),
                                epoch,
                                track: track_id,
                            },
                        ),
                        Duration::ZERO,
                    );
                }
                track = Some(driver.play_only(next));
            }
            Command::Pause(epoch) if current(&state, epoch) => {
                if track.as_ref().is_some_and(|track| track.pause().is_ok()) {
                    set_playback(&state, epoch, track_id, "paused", None);
                }
            }
            Command::Resume(epoch) if current(&state, epoch) => {
                if track.as_ref().is_some_and(|track| track.play().is_ok()) {
                    set_playback(&state, epoch, track_id, "playing", None);
                }
            }
            Command::Stop(epoch) if current(&state, epoch) => {
                if let Some(track) = track.take() {
                    let _ = track.stop();
                }
                set_playback(&state, epoch, track_id, "idle", None);
            }
            Command::Volume(epoch, volume) if current(&state, epoch) => {
                if let Some(track) = &track {
                    let _ = track.set_volume(volume);
                }
            }
            _ => {}
        }
    }
    driver.leave();
    driver.stop();
}

fn current(state: &Mutex<PlayerState>, epoch: u64) -> bool {
    state.lock().is_ok_and(|state| state.epoch == epoch)
}

struct VoiceEvents {
    state: Arc<Mutex<PlayerState>>,
    epoch: u64,
}

#[async_trait::async_trait]
impl EventHandler for VoiceEvents {
    async fn act(&self, event: &EventContext<'_>) -> Option<Event> {
        let Ok(mut state) = self.state.lock() else {
            return None;
        };
        if state.epoch != self.epoch {
            return None;
        }
        match event {
            EventContext::DriverConnect(_) | EventContext::DriverReconnect(_) => {
                state.connection = "ready";
                state.error = None;
            }
            EventContext::DriverDisconnect(_) => {
                state.connection = "disconnected";
                state.sources.clear();
            }
            EventContext::SpeakingStateUpdate(speaking) => {
                if let Some(user) = speaking.user_id {
                    state.sources.insert(speaking.ssrc, user.0);
                }
            }
            EventContext::ClientDisconnect(client) => {
                state.sources.retain(|_, user| *user != client.user_id.0);
            }
            EventContext::VoiceTick(tick) => {
                for (ssrc, voice) in &tick.speaking {
                    let Some(user) = state.sources.get(ssrc).copied() else {
                        continue;
                    };
                    let Some(capture) = state.listeners.get_mut(&user) else {
                        continue;
                    };
                    let Some(packet) = &voice.packet else {
                        continue;
                    };
                    let rtp = packet.rtp();
                    let payload = rtp.payload();
                    let Some(opus) = payload.get(
                        packet.payload_offset..payload.len().saturating_sub(packet.payload_end_pad),
                    ) else {
                        continue;
                    };
                    if opus.is_empty() || opus.len() > MAX_PACKET_BYTES {
                        capture.dropped += 1;
                        continue;
                    }
                    if capture.packets.len() >= PACKET_LIMIT {
                        capture.packets.pop_front();
                        capture.dropped += 1;
                    }
                    capture.packets.push_back(OpusPacket {
                        sequence: rtp.get_sequence().into(),
                        timestamp: rtp.get_timestamp().into(),
                        data: opus.to_vec(),
                    });
                }
            }
            _ => {}
        }
        None
    }
}

struct PlaybackEvents {
    state: Arc<Mutex<PlayerState>>,
    epoch: u64,
    track: u64,
}

#[async_trait::async_trait]
impl EventHandler for PlaybackEvents {
    async fn act(&self, event: &EventContext<'_>) -> Option<Event> {
        if let EventContext::Track(tracks) = event {
            if let Some((track, _)) = tracks.first() {
                match &track.playing {
                    PlayMode::Play => {
                        set_playback(&self.state, self.epoch, self.track, "playing", None)
                    }
                    PlayMode::Pause => {
                        set_playback(&self.state, self.epoch, self.track, "paused", None)
                    }
                    PlayMode::Stop | PlayMode::End => {
                        set_playback(&self.state, self.epoch, self.track, "idle", None)
                    }
                    PlayMode::Errored(_) => set_playback(
                        &self.state,
                        self.epoch,
                        self.track,
                        "error",
                        Some("audio playback failed"),
                    ),
                    _ => {}
                }
            }
        }
        None
    }
}
