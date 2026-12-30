# Displays (`--display`)

A display is a screen xng puts content on. It may run its maker's own
firmware, which we can talk to but not replace, like the Divoom Timebox-Evo and
Pixoo 64.

**State:** the messages for the Timebox-Evo match those of an independent
encoder byte for byte. A real Timebox-Evo showed pictures from xng on a Mac
(`address=`), and answered stills, animations, brightness and the clock. The
Linux Bluetooth connection has not been run with a real one yet. A Divoom
display with Wi-Fi showed pictures from xng over the network.

## Settings

`--display key=value,...`, repeatable; `display = "..."` or a list under
`[outputs]` in a station config; "Pixel display" in the desktop app.

| key | meaning |
|---|---|
| `driver` | `timebox-evo`, `pixoo-64`, or `terminal` for a picture of the screen on stderr |
| `address` | `timebox-evo`: Bluetooth address, `11:22:33:44:55:66` (Linux, macOS). `pixoo-64`: IP address or name, `192.168.1.50` |
| `channel` | RFCOMM channel, with `address` (default 1) |
| `port` | the serial port the system made for the paired display (Linux `/dev/rfcomm0`; on a Mac use `address`, see below) |
| `tcp` | `host:port` of anything that passes bytes on to the display unchanged |
| `brightness` | 0 to 100; left alone when omitted |
| `show` | `messages`, `aircraft`, `nearest`, `vessels`, `drones`, `latest`, joined by `+`; all by default |
| `seconds` | how long each figure stays (8) |
| `logo` | seconds the Airframes logo stays when the display comes online (5), up to 60; 0 for none |
| `size` | for `terminal`, e.g. `64x32` (16x16) |

A real display needs one of `address`, `port` and `tcp`; `terminal` takes none
of them, and `pixoo-64` takes only `address`. Pair a Bluetooth display with the
computer first. `xng display find` prints the value to use for paired displays
and for those on this network, and `xng display show` puts up a text. A figure with nothing to say is skipped.
When xng ends, a Timebox-Evo goes back to its clock and a Pixoo 64 to
the channel it was on.

The Airframes logo comes up first when xng starts and when a display is back
after more than a minute. A shorter interruption does not bring it back.

A display that is off or out of range never holds up decoding: xng tries again
after 5 seconds, then less and less often, up to every 5 minutes.

**Containers.** Linux only opens Bluetooth sockets in the host's network
namespace, so a container needs host networking (`--network host`) for
`address=`. Otherwise pass a serial port in and use `port=`, or use `tcp=`.

**macOS.** `address=` uses Apple's IOBluetooth, which needs a program's main
thread, so xng starts itself a second time as a relay and talks to that
(`src/outputs/display/mac.rs`). macOS asks once whether the program xng runs
in, such as Terminal or the XNG app, may use Bluetooth. A program that does not
declare Bluetooth use itself cannot pass it on: macOS then ends the relay, and
Privacy settings do not help. Start xng from Terminal instead. The serial port macOS
makes for a paired display (`/dev/cu.*`) worked for the first connection to a
real Timebox-Evo and not after: it takes every byte and the display gets none.

**No answer.** The display answers every picture. When it never does, xng says
so once and goes on. When it stops, xng connects again.

## The shared part: `crates/xng-display`

The crate is for every program that has something to show: xng, xng-mini
firmware, Airwaves OS and the Airwaves apps. It is `no_std`, has no required
dependencies and does no I/O.

1. **What to show** is a `Card`: icon, value, title, detail, colour. It says
   nothing about the screen. With the `serde` feature it is plain JSON, so one
   program can hand cards to another:
   `{"icon":"aircraft","value":"42","title":"Aircraft","color":[60,160,255]}`
2. **Drawing** fits the card to any size: icon and value on 16x16, scrolling
   when the text is too wide; title and detail as well from 40x32 up. `draw`
   only fills rectangles on a `Canvas`, so firmware can pass them straight to
   its panel without memory for a whole picture. `frames` makes whole pictures.
3. **Sending** to a screen with its own firmware: `Protocol` turns pictures
   into messages. The caller has the connection.

`MODELS` lists the displays. A new one is an entry there and, if it speaks
something new, a `Protocol`.

| sender | Timebox-Evo | Pixoo 64 |
|---|---|---|
| xng | built in: `src/outputs/display.rs` | built in, same file |
| xng desktop app | built in, through xng | built in, through xng |
| Airwaves OS | through the xng it runs, with the container note above | through the xng it runs |
| Airframes apps | the crate, over Bluetooth LE, see below | the crate, over HTTP |
| xng-mini | not over Bluetooth Classic: the ESP32-S3 and C5 only have Bluetooth LE. See below | not built; the boards have Wi-Fi |

## Timebox-Evo

16x16 colour, Bluetooth Classic serial port. The protocol is described in
`crates/xng-display/src/divoom.rs`, worked out from
[node-divoom-timebox-evo](https://github.com/RomRider/node-divoom-timebox-evo)
(MIT). `tests/divoom-vectors.txt` holds messages that library produced for
still pictures of 1 to 256 colours, an animation, brightness and the clock.

Scrolling text is uploaded once as an animation the display plays by itself.
xng waits 40 ms after each message, because the library's author reports that
the display disconnects above about 30 messages a second. A real one answers in
about 30 ms with `01 <length> 04 <command> 55 ...`, an animation once at its
end. xng looks only at whether an answer came.

**Bluetooth LE.** The MIT package
[divoom-protocol](https://pypi.org/project/divoom-protocol/) reports driving a
"TimeBox-Evo-audio" over Bluetooth LE, with different framing, a start-up
sequence of about 30 commands and small differences in the picture header. A
real one took the same messages as over Bluetooth Classic, in another wrapper,
without that sequence or pairing. The Airframes apps use this. It would let an
ESP32-S3 relay cards to one. xng itself does not use it.

## Pixoo 64

64x64 colour, Wi-Fi. It takes JSON commands over HTTP on port 80, with no
password and without Divoom's servers: `crates/xng-display/src/pixoo.rs`. Set
it up on the Wi-Fi with the Divoom app first. Anyone on the network can draw on
it, so xng only needs the address.

It does not announce itself, so `xng display find` asks every address in this
computer's /24 network for `GET /get`, which a Divoom display answers with
`Hello World divoom!`. That does not say which model it is. Give the display a
fixed address in the router, or `address=` stops working when it changes.

Every picture starts with a reset of the display's picture counter, because
other users of this interface report that it stops drawing when the counter
gets high. Text that is too wide scrolls as an animation of up to 60 pictures,
one message each.
