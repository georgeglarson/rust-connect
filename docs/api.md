# REST API

The web page, the command line and the Plasma widget all use it, so what they can
do, your programs can.

```bash
api() { printf 'X-API-Key: %s' "$(cat ~/.local/share/rust-connect/api_key)" | curl -H @- "$@"; }
api http://localhost:9090/api/v1/devices
```

The key goes through standard input because other users of the computer can read
the arguments of a program while it runs. If yours is [somewhere else](#the-key),
change the `cat` part.

## Every call

The daemon describes its own API in OpenAPI:

```bash
api http://localhost:9090/api-docs/openapi.json > openapi.json
```

Open that file in any OpenAPI viewer or client generator. To read it and try
calls in a browser, open <http://localhost:9090/docs>. It uses the key of the web
page, or asks for it.

These are the ones to start with:

```
GET    /api/v1/health                       Whether it runs, and which build; no key needed
GET    /api/v1/events                       What happens, as it happens (below)
GET    /api/v1/computer                     This computer: name, type, port, who can find it
POST   /api/v1/computer/check-for-updates   Ask GitHub now for a newer version
GET    /api/v1/devices                      Devices: found, connected, paired
POST   /api/v1/devices/{device_id}/pair     Pair
GET    /api/v1/devices/{device_id}/plugins  Every plugin, and whether it is on
PUT    /api/v1/devices/{device_id}/plugins/{name}   {"enabled": true}
GET    /api/v1/devices/{device_id}/settings  What is set for the device
PUT    /api/v1/devices/{device_id}/settings  The same fields; one left out stays as it is
GET    /api/v1/notifications                What the devices show
POST   /api/v1/devices/{device_id}/share/text   Send a text
```

## The key

The daemon makes a key on its first run and keeps it in the file `api_key` of its
data directory, which only you can read: `~/.local/share/rust-connect/api_key`,
unless `data_dir` in the [config file](configuration.md#the-config-file) says
otherwise. With `api_keys` in the config file, those are the keys and the file
does not count. A key is never logged.

Send it in the `X-API-Key` header. Every address needs it except
`/api/v1/health`, the web page itself, the empty viewer at `/docs`, and the call
with which `rust-connect open` signs the page in. Only `/api/v1/events` also takes it as `?api_key=`, because a
browser's `EventSource` cannot set headers.

The API listens on 127.0.0.1. If you open it to the network with `api_bind`
([configuration](configuration.md#the-config-file)), each address may make 100
requests a minute. It is plain HTTP: the key and everything else can be read on
the way.

## Answers

A JSON answer is `{ "status", "data", "metadata" }`. An error has `error` in place of
`data`, with a code such as `DEVICE_NOT_FOUND`.

`/api/v1/health` has a `build` object with `version`, `git_sha` and `dirty`, as
`rust-connect --version` prints them.

## Events

```bash
api -N http://localhost:9090/api/v1/events
```

`-N` disables curl's output buffering; without it the stream appears to
hang.

These are Server-Sent Events, not a WebSocket:

- The first frame after every connect is named `snapshot` and has the `data` of
  `GET /api/v1/devices`.
- After that, what devices and plugins do comes in frames without a name. Their
  JSON has a `kind`, such as `device.state_changed` or `plugin.notification`.
- A `lagged` frame says that some were dropped because you read too slowly. A new
  `snapshot` follows it.
- A `: keepalive` comment comes every 15 seconds.

Frames have an `id` that counts up, but the daemon does not resume from
`Last-Event-ID` yet: after a gap, use the snapshot.
