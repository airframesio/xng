# The management interface

How apps, the settings page and people set up and manage an Airframes decoder
board. It is the same over USB serial, on the board's own setup network, on a
network it has joined and over Bluetooth.

There are two kinds of board, told apart by `output` in
[`system/info`](#systeminfo). Everything here is about both, except where it says
otherwise:

- **`lines`**: ESP32-C5, S3 and P4 boards that receive with their own radio or an
  SX1262 and send raw frames for xng to decode.
- **`messages`**: ESP32-P4 boards with an RTL-SDR, which decode by themselves. See
  [Boards that decode](#boards-that-decode).

To work on an app without a board, run one on your computer:

```bash
cargo run -p xng-mini-core --example board                # port 8088
cargo run -p xng-mini-core --example board -- setup       # the same, in setup mode
cargo run -p xng-mini-ble --example bluetooth             # over Bluetooth, see tests/bluetooth.py
cargo run --release -p xng-mini-sdr --bin xng-mini-sdr-sim   # a board that decodes, port 8080
```

Their device password is `ABCD-EFGH-JKMN`. `web/index.html` is the settings page
and a complete client. The code is `crates/xng-mini-core/src/api.rs` and
`crates/xng-mini-sdr/src/http.rs`.

## Who may do what

| Reached over | Read | Change | Wi-Fi name and password, reset | Read the device password |
|---|---|---|---|---|
| USB serial | yes | yes | yes | yes |
| Setup network | yes | yes | yes | yes |
| Joined network | yes | [signed](#signing-a-change) | no | no |
| [Bluetooth](#bluetooth) | signed, but for `system/info` and `nonce` | signed | no | no |

The **device password** looks like `ABCD-EFGH-JKMN`. The board makes it up at its
first start, and again after a reset. It opens the setup network and signs changes
on a joined network. The **Wi-Fi password** can be set but never read:
`password_set` says whether there is one.

Reading on a joined network is open to everyone on that network, including the
names of the board and of the Wi-Fi network and what it receives.

## Setting up a board

**Over USB** (a desktop app). Open the serial port at 115200 baud, send
`GET /api/v1/key` and keep the answer. Offer the [networks](#wifinetworks) the board
hears, send the settings and a restart, then watch `network` in
[`status`](#status): it says `joined`, or why not.

**Over Wi-Fi** (a phone, or no app at all). Hold the BOOT button for 3 seconds.
The board restarts and opens the network `airframes-xxxxxx`, whose password is the
device password. A board with a screen shows both, also as a QR code with
`WIFI:T:WPA;S:<network>;P:<password>;;`, which a phone's camera can join with;
otherwise read the password over USB. Phones then open the page by themselves; the
address is `http://192.168.4.1/`. The Wi-Fi and Bluetooth radios do not receive meanwhile.
Setup ends with a restart, with the button again, or after 10 minutes without
a request. A loss of power ends it too. Boards that decode have Ethernet and no
setup network.

In setup mode, a `PUT config` with `wifi.join` on makes the board try that network
at once, while its own stays open. Ask for `status` every second until `network`
says `joined`, with the board's new `address`, or `failed`; send the settings again
to try again. The setup network moves to the other one's channel for this, so a
phone can lose it for some seconds: go on asking. Then restart the board. If it
cannot join after that, it opens the setup network again within two minutes, with
the reason in `status`.

**Finding it afterwards.** Once it has joined a network, the board announces
the multicast DNS service `_http._tcp` on port 80 with these TXT records:

| Record | |
|---|---|
| `product=Airframes Decoder` | tells it from other web servers |
| `id=e4b0638ad404` | its permanent ID, as `device_id` |
| `board=LilyGo T-Display S3 Long` | what it is |

It also answers to `airframes-xxxxxx.local`, where `xxxxxx` is the end of its ID.

## Requests

Bodies and answers are JSON. An error has the fitting status and
`{"error": "..."}`, worded for the person making the change. Ignore fields you
do not know.

**HTTP.** Everything but `GET` needs the header `X-Airframes: 1`, which a web
page elsewhere cannot send. Use the board's address or its `.local` name:
other `Host` names are refused. One request per connection, 5120 bytes at most.

**USB serial.** One line per request, one line back, which starts with `@`.
Opening or closing the port can restart a board: when no answer comes within 5
seconds, send the request again.

```text
GET /api/v1/key
@ 200 {"key":"ABCD-EFGH-JKMN"}
PUT /api/v1/config {"name":"Roof"}
@ 200 {"jobs":[...],"name":"Roof","wifi":{...}}
```

Received frames and `#` status lines appear between them.

| Request | |
|---|---|
| `GET /api/v1/system/info` | What the board is |
| `GET /api/v1/status` | What it is doing |
| `GET /api/v1/modes` | What it can receive |
| `GET /api/v1/config` | The settings |
| `PUT /api/v1/config` | Change the settings you send; answers with all of them |
| `GET /api/v1/lines` | The latest lines received, the oldest first |
| `POST /api/v1/system/reboot` | Restart. `{"mode":"setup"}`: into setup mode |
| `POST /api/v1/system/reset` | Erase all settings and passwords, and restart |
| `POST /api/v1/update`, `PUT /api/v1/update/<id>/<offset>` | [Install new firmware](#updating) |
| `GET /api/v1/wifi/networks` | Wi-Fi networks near the board. USB and setup network only |
| `GET /api/v1/nonce` | For the next signature |
| `GET /api/v1/key` | The device password. USB and setup network only |

### `system/info`

```json
{"product": "Airframes Decoder", "edition": "airwaves-os-mini", "product_name": "Airwaves OS Mini",
 "device_id": "e4b0638ad404", "device_name": "Roof", "hostname": "airframes-8ad404", "board": "LilyGo T-Display S3 Long", "firmware": "0.1.0",
 "image": "lilygo-t-display-s3-long", "screen": true,
 "uptime_seconds": 4711, "output": "lines", "auth": "signature", "mode": "network",
 "radios": {"wifi": true, "wifi_5ghz": false, "bluetooth": true, "sx1262": true}}
```

- `edition`: `airwaves-os-mini` for boards with a settings page, `xng-mini` for those
  that only decode or pass on. Fixed for each image. Show `product_name` as it is.
- `product` is the same for all of them.
- `mode`: `listen`, `network` (it joins one) or `setup`.
- `output`: `lines` (see [Reading what it receives](#reading-what-it-receives)).
- `image`: the release image for this board, which its [updates](#updating) come from.
- `screen`: whether it has one that this firmware uses.
- `auth`: `signature`. Changes over a network must be signed.

### `modes`

A list of what this board's radios can receive:

```json
{"id": "fanet", "label": "FANET", "group": "aviation", "radio": "sx1262",
 "channels": [868200000], "max_channels": 1,
 "choices": [{"hz": 868200000, "label": "Europe"}, {"hz": 920800000, "label": "Americas and Oceania"}],
 "needs": null, "feeds_airframes": false}
```

`group` is `aviation`, `marine` or `other`. `channels` is used when a job names
none. `max_channels` is 0 when the radio finds its own way.

Some modes have one more thing to set, in `options`:

```json
{"id": "meshtastic", "label": "Meshtastic", "radio": "sx1262",
 "channels": [906875000], "max_channels": 1, "choices": [{"hz": 906875000, "label": "US"}, ...],
 "options": [{"id": "preset", "label": "Preset", "default": "long-fast", "choices": [
   {"value": "long-fast", "label": "LongFast", "channels": [{"hz": 906875000, "label": "US"}, ...]},
   {"value": "short-fast", "label": "ShortFast", "channels": [{"hz": 918875000, "label": "US"}, ...]}]}]}
```

A choice with `channels` of its own has them in place of the mode's `choices`.

| Mode | Radio | Option |
|---|---|---|
| `rid-wifi`, `wifi-drones` | Wi-Fi | `channel`: `hop` or a channel number, 5 GHz ones where the board has it |
| `rid-bt`, `ble` | Bluetooth | |
| `fanet`, `ads-l`, `ais`, `meshcore`, `aprs-lora`, `atcs` | SX1262 | |
| `meshtastic` | SX1262 | `preset` |
| `pocsag` | SX1262 | `speed`, in bit/s |

### `config`

```json
{"name": "Roof",
 "jobs": [{"mode": "rid-wifi", "channels": [], "options": {"channel": "hop"}},
          {"mode": "rid-bt", "channels": []},
          {"mode": "meshtastic", "channels": [869525000], "options": {"preset": "long-fast"}}],
 "wifi": {"join": true, "ssid": "home", "password_set": true, "stream": false},
 "bluetooth": {"connect": true},
 "screen": {"logo_seconds": 5}}
```

- `name`: up to 40 characters. Empty: the board's model and the end of its ID.
- `jobs`: at least one, at most one per radio; all run at once. Send the whole
  list. A `channels` entry is in Hz, between 150 and 960 MHz for the SX1262; it
  need not be one of the choices. An option you leave out gets its default.
- `wifi.join`: join this network. The Wi-Fi radio then hears drones only on
  that network's channel, whatever its `channel` option says.
- `wifi.password`: write only. 8 to 63 characters, or empty for an open network.
- `wifi.stream`: offer the lines on TCP port 4164.
- `bluetooth.connect`: let apps connect over [Bluetooth](#bluetooth). On unless you
  turn it off. Only on boards with Bluetooth.
- `screen.logo_seconds`: how long the logo shows after a start, 0 to 60; 0 for none.
  Only on boards with a screen.

Send only what changes; inside `wifi`, `bluetooth` and `screen` too. A change is taken whole or not at
all. `jobs`, `name` and `bluetooth` take effect at once, `screen` at the next start, `wifi` after a restart, which
`restart_needed` in `status` asks for.

### `wifi/networks`

```json
{"scanning": false,
 "networks": [{"ssid": "home", "rssi_dbm": -52, "channel": 6, "security": "password"}]}
```

Wi-Fi networks near the board, the strongest first, one entry per name, at most 24.
Over USB and in setup mode only: the names tell where a board is. `security` is
`open`, `password` or `unsupported` (company log-ins, WEP, and WPA3 without WPA2). Over USB a request
starts a search unless the list is under 10 seconds old: ask again while `scanning`
is true. In setup mode the list is from just before the setup network opened. The
board transmits for a search. 404: no Wi-Fi, or older firmware.

### `status`

```json
{"boot": 2882343476, "restart_needed": false, "address": "192.168.1.20",
 "messages": {"total": 12, "by_mode": {"rid-wifi": 12}},
 "radios": {"wifi": {"state": "listening", "mode": "rid-wifi", "error": null},
            "sx1262": {"state": "error", "mode": "fanet", "error": "No answer from the SX1262. Is it connected?"}},
 "wifi_frames": 15409, "wifi_dropped": 0, "bluetooth_adverts": 830,
 "network": {"state": "joined", "error": null},
 "update": {"state": "idle", "received": 0, "size": 0, "rolled_back": false},
 "sx1262_packets": 0, "sx1262_bad_packets": 0, "memory_free": 60000}
```

- `boot` differs after every start: the counters began again.
- `network.state`: `off`, `joining`, `joined` or `failed`, for the network in
  `config`. `network.error`: `password`, `not_found`, `no_address` or `other`. A
  board that failed goes on trying, except in setup mode.
- `state` of a radio: `listening`, `off`, `paused` (during setup) or `error`.
- `update`: see [Updating](#updating).
- `wifi_frames` and `bluetooth_adverts` count traffic of any kind, which shows
  that the radio receives.

## Updating

Over a joined network, the setup network or Bluetooth; over USB, flash the board
instead. The settings stay.

**What to send.** Each release has an `images.json`. Take the entry whose `image` is
that of the board:

```json
{"version": "0.2.0", "images": [
  {"image": "lilygo-t-display-s3-long", "file": "airwaves-os-mini-0.2.0-lilygo-t-display-s3-long.bin",
   "size": 1494432, "sha256": "...", "update": {"offset": 65536, "size": 1428896, "sha256": "..."}}]}
```

The update is what `file` holds from `update.offset` on. An entry without `update`
can only be flashed over USB. In a file that somebody picked, the firmware starts at
0 or 65536: where the number at byte 32 is `0xABCD5432` (little endian). Its version is the text
at byte 48 and its image the text at byte 80, both 32 bytes, filled up with zeros.

**How.** Announce it, signed like any other change:

```text
POST /api/v1/update  {"image": "lilygo-t-display-s3-long", "size": 1428896, "sha256": "..."}
200                  {"id": "9f2c...", "block": 4096, "received": 0}
```

Then send it in order, each `block` as the raw body of
`PUT /api/v1/update/<id>/<offset>`, the last one with what is left. These need no
signature: the hash was signed. Each answer has `received`; go on from there. A block
may be sent again when its answer was lost, also over a new connection: keep trying for
up to 60 seconds, as connections do break off. After the last one the board checks the
hash, answers `{"received": 1428896, "restarting": true}` and restarts. That answer
can get lost too.

| Error | |
|---|---|
| 400 | Over USB |
| 404 | No such update, for example after 60 seconds without a block: start again |
| 409 | For another board, or the last update is not finished. For a block out of order, with `received` |
| 422 | Too large, damaged, or not firmware for this board. Nothing has changed |

**Whether it worked.** The new version is on trial first: it has to run for 20
seconds, and to join the network again if the board was on one. Otherwise the old
version comes back by itself: within seconds when the new one crashes at its start,
after about 3 and a half minutes when it hangs or cannot join. The board does not
answer in the meantime if it hangs, so wait 4 minutes before you call it lost. Ask
for `status` until `update.state` is `idle`:

- `state`: `idle`, `receiving` (with `received` and `size`), `restarting` or `trial`.
- `rolled_back`: the last update did not work, and this is the version from before.

The Wi-Fi and Bluetooth radios do not receive during the transfer.

## Bluetooth

The board advertises the service below, and its hostname `airframes-xxxxxx` in the scan
response, unless `bluetooth.connect` is off or it is in setup mode.

| | |
|---|---|
| Service | `4a799a7a-956c-4356-a502-9ec025244027` |
| Requests, write with or without response | `4a799a7b-956c-4356-a502-9ec025244027` |
| Answers, notify | `4a799a7c-956c-4356-a502-9ec025244027` |

Subscribe to the answers, then write requests as over HTTP/1.1, cut into pieces of
up to the MTU less 3 bytes. Answers come back cut in the same way:

```text
POST /api/v1/update HTTP/1.1
Host: airframes-8ad404
X-Airframes: 1
Authorization: Airframes <nonce> <signature>
Content-Length: 118

{"image": ...}
```

- One request at a time: wait for the answer before the next. Writes without response
  are faster; use pieces of 180 bytes or more for them.
- Only `system/info` and `nonce` can be read without a signature. A signed `GET` has
  an empty body.
- There is no pairing, and nothing is encrypted. The device password, the Wi-Fi
  password and the network list are not available this way.
- One app at a time. The board closes the connection after 30 seconds of silence, 5
  seconds into an unfinished request, or after one it cannot read.

## Signing a change

On a joined network, get a nonce and send with the request:

```text
Authorization: Airframes <nonce> <signature>
```

The signature is the HMAC-SHA256, in lower-case hex, with the device password as
the key, of the method, path, nonce and body, with a line feed after each of the
first three. A path with `?` is signed with all that follows it. A nonce works once
and for a minute. Take the password in capitals, with its dashes.

An example to test against:

| | |
|---|---|
| Key | `ABCD-EFGH-JKMN` |
| Method, path | `PUT`, `/api/v1/config` |
| Nonce | `000102030405060708090a0b0c0d0e0f` |
| Body | `{"name":"Roof"}` |
| Signature | `b516901ae1ecc9496ee6b83bfc1263cd5516982d1980b39e625dcd3e11d9b64c` |

The answer to a signed request is signed too, so that nothing else on the network can
pose as the board: `X-Airframes-Signature` is the HMAC-SHA256 with the same key of
`answer`, the request's signature, the status and the body as sent, with a line feed
after each of the first three. `GET` requests may be signed for this. A `401` and the
answer to a request without a signature have none, and neither has older firmware.
For the request above, answered with `200` and the body `{"name":"Roof"}`, it is
`a5d102a81a7ba7f9c8ce860e3230a0ce1e02865e822c13b2b8ec429c85756a87`.

`401` means the signature is wrong or the nonce is used up. The request is not
encrypted. That is why the Wi-Fi password cannot be changed this way.

## Reading what it receives

The board sends raw frames as text lines, the same on every path; the README
lists them. xng decodes them:

```bash
nc airframes-8ad404.local 4164 | xng extern --format mini   # with wifi.stream on
```

`lines` in the interface has the latest 24, as
`{"seq": 12, "mode": "fanet", "line": "fanet rssi=-97 ..."}`; `seq` counts from
the start of the board.

## Boards that decode

An ESP32-P4 with an RTL-SDR has no `radios` in `system/info`, `output` is
`messages`, `mode` is always `network`, and `temperature_c`, `memory_free` and
`clock_set` are added. Setup, the device password, signing and the USB lines are
as above. These differ:

- **`modes`** has no `radio` and `choices`; several `channels` can be given, up to
  `max_channels`, and `needs` names an antenna or dongle beyond the usual.
- **`config`** has no `wifi`. Up to 8 `jobs` take turns on the one tuner,
  `dwell_seconds` each. Also `gain_tenths_db` (`null`: automatic), `ppm`,
  `bias_tee`, `station`, `feed_airframes` and `udp`, a list of `host:port`. All
  take effect at once.
- **`status`** has `radio` (`searching`, `listening` or `error`, with `model`,
  `mode` and `channels`) in place of `radios`, and `level_dbfs`, `cpu`, `lost` and
  `feed`.
- **`GET /api/v1/messages?since=<seq>&limit=<n>`** in place of `lines`: decoded
  messages as `{"seq": 1, "message": {...}}`, in xng's own JSON.
- **There is no settings page, no Bluetooth and no updating over the network yet**;
  use an app or USB.

Messages also go out on TCP 15550, as JSON lines in the format of acarsdec,
dumpvdl2, dumphfdl or JAERO, and Mode S frames on TCP 30005 in Beast format.
