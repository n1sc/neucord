use std::{
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Mutex, OnceLock},
    time::Duration,
};

use reqwest::Client;
use serde_json::json;
use tokio::runtime::{Builder, Runtime};

use crate::player::{Player, Request};

const MAX_PLAYERS: usize = 64;
const MAX_INPUT: usize = 16 * 1024;

struct Slot {
    player: Player,
    input: Vec<u8>,
    output: Vec<u8>,
}

#[derive(Default)]
struct Registry {
    next: i64,
    slots: HashMap<i64, Slot>,
}

struct Shared {
    runtime: Runtime,
    http: Client,
    registry: Mutex<Registry>,
}

static SHARED: OnceLock<Option<Shared>> = OnceLock::new();

fn shared() -> Option<&'static Shared> {
    SHARED
        .get_or_init(|| {
            let runtime = Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .ok()?;
            let http = Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .build()
                .ok()?;
            Some(Shared {
                runtime,
                http,
                registry: Mutex::default(),
            })
        })
        .as_ref()
}

fn guarded(action: impl FnOnce() -> Option<i64>) -> i64 {
    catch_unwind(AssertUnwindSafe(action))
        .ok()
        .flatten()
        .unwrap_or(-1)
}

fn with_player(id: i64, action: impl FnOnce(&mut Slot) -> Option<i64>) -> Option<i64> {
    let mut registry = shared()?.registry.lock().ok()?;
    action(registry.slots.get_mut(&id)?)
}

#[unsafe(no_mangle)]
pub extern "C" fn neucord_audio_open() -> i64 {
    guarded(|| {
        let shared = shared()?;
        let mut registry = shared.registry.lock().ok()?;
        if registry.slots.len() >= MAX_PLAYERS {
            return None;
        }
        let id = registry.next.checked_add(1)?;
        registry.next = id;
        registry.slots.insert(
            id,
            Slot {
                player: Player::new(&shared.runtime, shared.http.clone()),
                input: Vec::new(),
                output: Vec::new(),
            },
        );
        Some(id)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn neucord_audio_reset(id: i64) -> i64 {
    guarded(|| {
        with_player(id, |slot| {
            slot.input.clear();
            slot.output.clear();
            Some(0)
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn neucord_audio_write(id: i64, chunk: i64, bytes: i64) -> i64 {
    guarded(|| {
        with_player(id, |slot| {
            if !(1..=7).contains(&bytes) || slot.input.len() + bytes as usize > MAX_INPUT {
                return None;
            }
            slot.input
                .extend_from_slice(&chunk.to_le_bytes()[..bytes as usize]);
            Some(0)
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn neucord_audio_command(id: i64) -> i64 {
    guarded(|| {
        with_player(id, |slot| {
            let request = serde_json::from_slice::<Request>(&slot.input);
            slot.input.clear();
            let value = match request {
                Ok(request) => slot.player.request(request),
                Err(_) => Err("invalid voice request"),
            };
            let response = match value {
                Ok(value) => json!({"value":value}),
                Err(error) => json!({"error":error}),
            };
            slot.output = serde_json::to_vec(&response).ok()?;
            // All response fields are fixed ASCII strings, numbers or Base64.
            if !slot.output.is_ascii() {
                return None;
            }
            Some(slot.output.len() as i64)
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn neucord_audio_read(id: i64, offset: i64) -> i64 {
    guarded(|| {
        with_player(id, |slot| {
            let offset = usize::try_from(offset).ok()?;
            let remaining = slot.output.get(offset..)?;
            if remaining.is_empty() {
                return None;
            }
            let count = remaining.len().min(7);
            let mut chunk = [0; 8];
            chunk[..count].copy_from_slice(&remaining[..count]);
            Some(i64::from_le_bytes(chunk))
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn neucord_audio_close(id: i64) -> i64 {
    guarded(|| {
        let mut registry = shared()?.registry.lock().ok()?;
        registry.slots.remove(&id)?;
        Some(0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn request(handle: i64, value: Value) -> Value {
        let payload = value.to_string();
        assert_eq!(neucord_audio_reset(handle), 0);
        for bytes in payload.as_bytes().chunks(7) {
            let mut chunk = [0; 8];
            chunk[..bytes.len()].copy_from_slice(bytes);
            assert_eq!(
                neucord_audio_write(handle, i64::from_le_bytes(chunk), bytes.len() as i64),
                0
            );
        }
        let len = neucord_audio_command(handle);
        assert!(len > 0);
        let mut result = Vec::new();
        for offset in (0..len).step_by(7) {
            let chunk = neucord_audio_read(handle, offset).to_le_bytes();
            result.extend_from_slice(&chunk[..(len - offset).min(7) as usize]);
        }
        serde_json::from_slice(&result).unwrap()
    }

    #[test]
    fn handles_are_independent_and_close_invalidates_them() {
        let first = neucord_audio_open();
        let second = neucord_audio_open();
        assert!(first > 0 && second > first);
        assert_eq!(neucord_audio_write(first, 0, 8), -1);
        assert_eq!(neucord_audio_read(first, -1), -1);
        let status = request(second, json!({"op":"status"}));
        assert_eq!(status["value"]["connection"], "disconnected");
        assert_eq!(neucord_audio_close(first), 0);
        assert_eq!(neucord_audio_reset(first), -1);
        assert_eq!(request(second, json!({"op":"status"})), status);
        assert_eq!(neucord_audio_close(second), 0);
    }

    #[test]
    fn validates_requests_without_sending_credentials_to_untrusted_hosts() {
        let player = neucord_audio_open();
        assert!(player > 0);
        let result = request(
            player,
            json!({
                "op":"connect","guild":"1","user":"2","channel":"3",
                "endpoint":"example.org","session":"test","token":"test"
            }),
        );
        assert_eq!(result["error"], "voice endpoint must be a Discord host");
        assert_eq!(
            request(
                player,
                json!({"op":"play","source":"sound.wav","remote":false})
            )["error"],
            "voice connection is not ready"
        );
        assert_eq!(neucord_audio_close(player), 0);
    }
}
