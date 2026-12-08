# Neucord

Neucord is a Neutron module for Discord Bot API v10. It offers awaitable REST calls, embed and message builders, slash commands and interaction responses, plus an optional Gateway client. Use the generic REST call for resources such as guilds, channels, members, roles, threads, moderation and webhooks.

## Install

From your Neutron app directory, run:

```sh
ntsc pkg install neucord
```

REST and slash command helpers work with `use neucord` and Neutron's standard library.

```nt
use neucord
use os

async fun main() -> int {
    var string token = discord_token()
    var string channel = os.getenv("DISCORD_CHANNEL_ID")
    var Embed embed = Embed("Hello", "Sent from Neutron.")
    var string payload = message("", "[" + embed.to_json() + "]", "")
    var string response = await send_message(copy(token), copy(channel), copy(payload))
    discord_check(response)
    return 0
}
```

Set `DISCORD_TOKEN` and `DISCORD_CHANNEL_ID` before running the app. Discord IDs are strings throughout the API. The message builder disables mentions by default. Pass `""` to omit embeds, components, or a request body.

## REST and slash commands

| API | Use |
| --- | --- |
| `await discord_rest(token, method, route, body)` | Bot-authenticated REST. Pass a route like `/guilds/123/members?limit=100` and a JSON body. |
| `await discord_request(method, route, body, authorization, content_type, audit_reason)` | REST with explicit authorization and optional audit reason. Supports JSON and URL-encoded forms. Use an empty authorization string on tokenized routes. |
| `discord_status(response)`, `discord_body(response)`, `discord_check(response)` | Read Discord's status and body, or raise on a non-2xx response. |
| `field(document, name)`, `string_field(document, name)`, `items(array_json)` | Read JSON values while keeping IDs and string escapes intact. |
| `slash_command(name, description, options)` | Build a slash command. Pass JSON options or `""`. |
| `await upsert_command(token, app, guild, command)` | Register or update one command. An empty guild registers globally. |
| `await replace_commands(token, app, guild, commands)` | Replace the complete command list in the given scope. |
| `await reply(interaction, token, payload)`, `await defer_reply(interaction, token, ephemeral)` | Send or defer the initial response. |
| `await respond(interaction, token, kind, data)` | Send any interaction callback, including updates, autocomplete and modals. |
| `await discord_webhook(method, webhook, token, message_id, data)` | Execute a webhook or manage a webhook message. For interaction follow-ups, use the application ID and interaction token. Use `@original` to address the original response. |

Use `segment(value)` for a dynamic route segment. REST retries HTTP 429 responses up to three times when Discord supplies a `retry_after` of up to 60 seconds. Calls use Neutron's synchronous HTTP transport inside awaitable functions. The runtime can schedule other goroutines while a request waits.

## Gateway and the ping example

For live events, import `.ntsc/neucord/src/gateway.nt` alongside `use neucord`. The existing `websocket` package provides WSS and uses its platform OpenSSL helper. REST, message handling and Gateway signaling run in Neutron.

For the [ping example](examples/ping/main.nt), copy its `main.nt` and `neutron.toml` into a project, then install Neucord.

```sh
ntsc pkg install neucord
```

Approve Neucord's post-install script to build Gateway and voice together. The build uses `make`, a C compiler, the OpenSSL development libraries, Rust, Cargo, and the Opus development library. For a Gateway-only setup, decline the script and run `make -f .ntsc/neucord/Makefile gateway`. To enable Gateway in an existing app, copy the `[ffi]` settings from the [ping manifest](examples/ping/neutron.toml). The installer fetches the WebSocket package as a dependency.

Enable **Message Content Intent** on the application's **Bot** page in the Discord Developer Portal, then export `DISCORD_TOKEN` and run `ntsc run`. Type `!ping` in a server channel the bot can read and send embeds in. It replies with a **Pong!** embed as soon as the bot is connected. Set `DISCORD_GUILD_ID` to register `/ping` in a test server, or leave it empty for global registration.

Create a `discord_gateway(token, intents)`, then call `bot.next_event()` regularly from one goroutine. It returns a raw dispatch or an empty string. `event_name(packet)` and `event_data(packet)` read the event. The client handles Identify, heartbeats, and reconnect or resume. Use `DiscordGateway(token, intents, shard, shard_count)` for explicit shard configuration and `bot.shutdown()` to close the connection.

## Voice signaling

Include the `GUILD_VOICE_STATES` intent (128). Once the bot is ready, create `DiscordVoiceSession(guild_id, bot_user_id)` and call `bot.join_voice(voice, channel_id, mute, deaf)`. Feed each packet from `bot.next_event()` into `voice.observe(packet)`. `voice.signaling_ready()` becomes true after Discord sends both the bot's voice state and the voice server allocation. Call `bot.leave_voice(voice)` to leave and clear the local voice credentials. Both commands return false when the Gateway could not send the request.

`bot.set_voice_state(guild, channel, mute, deaf)` sends a raw membership update. An empty channel leaves voice. Stage and voice resource routes are available through REST.

## Voice audio

Import `.ntsc/neucord/src/audio.nt` to open a `DiscordAudio()` player. The optional native library uses Songbird for the voice WebSocket, binary UDP, DAVE encryption and Opus. The FFI methods exchange integers only. The native code owns and validates each player handle and its buffers.

Call `audio.sync(voice)` after `voice.observe(packet)` returns true. Audio connects in the background once signaling is ready. Check `string_field(audio.status(), "connection")` for `"ready"` before calling `play_file(path)` or `play_url(url)`. `status()` reports `connection`, `playback`, and an asynchronous `error` when present. `pause()`, `resume()`, `stop()`, and `set_volume(multiplier)` control playback.

Join with `deaf=false` to receive audio. `subscribe(user_id)` enables buffering for that user. `receive(user_id, limit)` drains packets containing `sequence`, `timestamp`, and `opus_base64`, plus a count of dropped packets. Resubscribe after moving to a new voice session. Use `unsubscribe(user_id)` to discard a subscription. Call `audio.shutdown()` to release the player and `bot.leave_voice(voice)` to leave the channel.

The Linux [voice demo](examples/voice/main.nt) joins a configured channel, plays a local file, and leaves when playback finishes. Copy its `main.nt` and `neutron.toml` into a project, then install Neucord.

```sh
ntsc pkg install neucord
```

Approve Neucord's post-install script to build the native libraries. With an older version of NTSC, you can run `make -f .ntsc/neucord/Makefile voice` after installing.

Set `DISCORD_TOKEN`, `DISCORD_GUILD_ID`, `DISCORD_VOICE_CHANNEL_ID`, and `NEUCORD_AUDIO_FILE`, then run `ntsc run`. The bot needs permission to connect and speak. Set `NEUCORD_CAPTURE_USER_ID` to also print received Opus packet counts for that user. The [demo manifest](examples/voice/neutron.toml) shows the native library link settings.

REST currently handles text and JSON. Binary multipart uploads, binary response bodies, and signature verification for public HTTP interaction endpoints remain unsupported. The `/ping` example uses Gateway interactions.

## Verify

Run `./tests/run.sh` for the local REST exchange, 429 retry, payload checks and voice signaling. Run `./tests/run.sh --gateway` for Gateway session checks. Set `NEUCORD_LIVE_GATEWAY=1` to also check Discord's public REST endpoint and verified TLS WebSocket upgrade without a bot token. Run `./tests/run.sh --audio` to build the native library and exercise the Neutron audio API without a token.
