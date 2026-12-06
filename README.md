# clime-monitor

A desk display for [climed](https://github.com/jharmn/climed). It runs on an **Onion Omega2+**
with the **OLED Expansion** (on a Power Dock), subscribes to a climed device's MQTT topics and
shows the latest temperature and humidity. When the temperature leaves its limits, the screen
plays an animated alert.

Like climed, it joins your [Tailscale](https://tailscale.com) network **in-process** with
[tailscale-rs](https://github.com/tailscale/tailscale-rs), so the Omega needs no `tailscaled`,
no VPN package and no open ports.

> [!WARNING]
> tailscale-rs is pre-1.0 and unaudited. clime-monitor pins it to the same commit as climed, and
> can be built without it (see [Network modes](#network-modes)).

## Contents

- [The display](#the-display)
- [Hardware](#hardware)
- [How it works](#how-it-works)
- [Quick start](#quick-start)
- [Building](#building)
- [Installing on the Omega](#installing-on-the-omega)
- [Command-line usage](#command-line-usage)
- [Configuration reference](#configuration-reference)
- [MQTT topics](#mqtt-topics)
- [Network modes](#network-modes)
- [Tailnet access rules](#tailnet-access-rules)
- [Development](#development)
- [Troubleshooting](#troubleshooting)
- [Known limitations](#known-limitations)
- [Roadmap](#roadmap)

## The display

```text
          Normal                                Alert (animated)
┌────────────────────────────┐      ┌────────────────────────────┐
│greenhouse                 ●│      │greenhouse                 ●│
│────────────────────────────│      │────────────────────────────│
│21.4°C         ▲            │      │█31.2°C█        ╭─╮   ^     │  temperature flashes inverted
│48.3%          hi 30.0      │      │48.3%           │█│     ^   │  mercury surges / drains,
│               lo  5.0      │      │                ███   ^     │  chevrons scroll up / down
│updated 12s ago             │      │██████ TOO HOT >30.0°C █████│  banner flashes
└────────────────────────────┘      └────────────────────────────┘
```

| Area | Shows |
|---|---|
| Header | The climed device name (from `mqtt.topic_prefix`) and a link dot: **solid** when subscribed, **blinking ring** while connecting, **✕** when the broker can't be reached |
| Temperature | Latest reading in °C (`--.-°C` until the first reading arrives) |
| Humidity | Latest relative humidity in % |
| Right column | Normally: a trend arrow (▲ rising, ▼ falling, ▬ steady, comparing the last two readings) and the local `hi`/`lo` limits. During an alert: an animated thermometer and scrolling chevrons |
| Footer | `updated 12s ago`, or `STALE: 7m ago`, `sensor offline`, `broker unreachable`, `connecting...`, `waiting for data`. During an alert: a flashing `TOO HOT` / `TOO COLD` banner |

### What triggers the alert

The alert shows when either of these is true:

1. climed has raised `temp_high` or `temp_low` and not yet cleared it.
2. The latest reading is outside the monitor's own `[thresholds]`. These are optional, and an
   alert clears only once the temperature is back inside the limit by `hysteresis_c`.

If climed's limits differ from the monitor's, whichever is tighter wins. The banner quotes the
limit that actually triggered, and marks climed's with `climed`. To alert only on the monitor's
own limits, set `thresholds.climed_alerts = false`.

**Too hot:** the mercury surges upward and the chevrons scroll up. **Too cold:** the mercury drains
and the chevrons scroll down. In both cases the temperature and the footer banner flash
inverted about every 0.6 s.

> [!TIP]
> climed's alerts aren't retained by the broker. After the monitor restarts or reconnects, it only
> learns of an alert that's still going on at climed's next reminder (hourly by default). Set the
> monitor's `[thresholds]` to match climed's so the alert shows from the first reading.

## Hardware

| Part | Notes |
|---|---|
| [Onion Omega2+](https://onion.io/omega2/) | MediaTek MT7688: 580 MHz MIPS32r2 little-endian, **no FPU**, 128 MB RAM, 32 MB flash, OpenWrt with musl |
| [OLED Expansion](https://onion.io/store/oled-expansion/) | 0.96" 128×64 monochrome, SSD1306 controller on I2C bus 0 at address `0x3C` |
| Power Dock (or any dock with an expansion header) | Power only; no software needed |

A climed sensor must already publish to an MQTT broker that the Omega can reach.

**Tested on** an Omega2+ with the OLED Expansion on a Power Dock, running Onion's OpenWrt 18.06.1
firmware (kernel 4.14.81). It has run continuously and stably there, connected to a climed sensor
through the embedded tailnet node. On that device it uses about 4.4 MB of RAM and about 4.5 MB of
flash (the overlay filesystem compresses the 11 MB binary), so no SD card is needed.

## How it works

```text
                     tailnet (WireGuard, userspace)
 climed ──MQTT──▶ broker ◀──────────────────────── clime-monitor (Omega2+)
                                                    │
                    ┌───────────────────────────────┤
                    │ network task (tokio)          │ display thread
                    │  tailscale-rs node            │  renders a frame every 200 ms
                    │  MQTT session (QoS 0 sub)     │  sends only changed pixels over I2C
                    │  parse → update Snapshot ─────┼─▶ watch channel ─▶ SSD1306 OLED
                    └───────────────────────────────┘
```

- **Network:** `tailscale-rs` brings up a userspace tailnet node inside the process. The monitor
  opens a TCP stream through it to the broker, then runs a minimal MQTT 3.1.1 subscriber over
  that stream, using rumqttc's packet codec. rumqttc's own event loop can only dial OS sockets.
  If the connection drops, it reconnects with exponential backoff (2 s to 60 s).
- **State:** each message updates a `Snapshot` (latest reading, link state, alert state), shared
  with the display through a `tokio::sync::watch` channel.
- **Display:** a dedicated thread renders the snapshot with `embedded-graphics` into a
  framebuffer at 5 fps. It writes to the panel only when the frame changed, and then only the
  region that changed. A full frame takes about 100 ms over the Omega's 100 kHz I2C, a digit
  change a few ms. If the panel stops responding, the thread reopens it every 5 s.
- **Shutdown:** on SIGTERM or Ctrl-C it blanks and switches off the panel and stops the tailnet
  node cleanly.

## Quick start

```sh
# 1. Build (needs Docker; ~7 min the first time)
./scripts/build-omega.sh

# 2. Copy to the Omega
scp -O dist/clime-monitor root@omega-XXXX.local:/usr/bin/
scp -O deploy/clime-monitor.init root@omega-XXXX.local:/etc/init.d/clime-monitor
ssh root@omega-XXXX.local 'mkdir -p /etc/clime-monitor'
scp -O deploy/config.example.toml root@omega-XXXX.local:/etc/clime-monitor/config.toml

# 3. On the Omega: edit the config, test, start
vi /etc/clime-monitor/config.toml
clime-monitor check
clime-monitor demo          # OLED test, Ctrl-C to stop
chmod +x /etc/init.d/clime-monitor
/etc/init.d/clime-monitor enable && /etc/init.d/clime-monitor start
```

## Building

### For the Omega (cross-compile)

```sh
./scripts/build-omega.sh     # → dist/clime-monitor, a static soft-float binary (~11 MB)
```

The only host requirement is Docker. Extra arguments go to `cargo`, for example
`./scripts/build-omega.sh --no-default-features`.

Rust supports the Omega2 as the tier-3 target `mipsel-unknown-linux-musl`. Two things make
this build different from a normal cross-compile:

- **Everything must be soft-float.** The MT7688 has no FPU, so a single hardware floating-point
  instruction crashes the program. Off-the-shelf mipsel musl toolchains (such as
  `rust-musl-cross`) are hard-float, and linking them in also mixes float calling conventions
  between Rust and C. [`scripts/Dockerfile.omega`](scripts/Dockerfile.omega) uses
  [zig](https://ziglang.org), through [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild),
  as the C compiler and linker. Zig supplies a soft-float musl and also builds the C crypto code
  (aws-lc) that tailscale-rs uses.
- **std is built from source** with nightly `-Zbuild-std=std,panic_abort`, because rustup has no
  prebuilt std for tier-3 targets. This also keeps LTO and `panic = "abort"` working.

The build script checks its own output: it fails unless `readelf` reports
`FP ABI: Soft float` and `objdump` finds no FPU instructions.

The Docker image takes build arguments: `ZIG_VERSION` (default `0.14.1`) and `NIGHTLY` (default
`nightly`; set a dated nightly such as `nightly-2026-12-01` for reproducible builds).

### Smoke test without hardware

The build image includes qemu, so you can run the MIPS binary on any machine:

```sh
docker run --rm -it -v "$PWD":/src -w /src clime-monitor-omega-build \
  qemu-mipsel dist/clime-monitor demo --terminal
```

### For your workstation

```sh
cargo build                      # with tailscale-rs
cargo build --no-default-features
```

Requires Rust 1.92 or newer. The OLED driver is only compiled on Linux. On other systems, use
`--terminal`.

## Installing on the Omega

| File | Install to |
|---|---|
| `dist/clime-monitor` | `/usr/bin/clime-monitor` |
| `deploy/clime-monitor.init` | `/etc/init.d/clime-monitor` (make it executable) |
| `deploy/config.example.toml` | `/etc/clime-monitor/config.toml` (then edit) |

Recent OpenSSH `scp` uses SFTP, which the Omega's Dropbear doesn't serve. Use `scp -O`.

The init script runs under OpenWrt's procd. It restarts the monitor if it exits and sends its
output to the system log:

```sh
/etc/init.d/clime-monitor enable     # start at boot
/etc/init.d/clime-monitor start
/etc/init.d/clime-monitor reload     # after editing the config (restarts only if it changed)
logread -f -e clime-monitor          # follow the logs
```

The tailnet identity is saved to `/etc/clime-monitor/tailscale_state.json`, which is created on
first start. Once the node has registered, the auth key isn't used again. You can remove it from
the config.

**Flash space:** the binary is about 11 MB. Check free space with `df -h /overlay`. If it's tight,
put the binary on a microSD card and change `PROG` in the init script.

## Command-line usage

```text
clime-monitor [--config PATH] [COMMAND]

Commands:
  run    Subscribe to climed and drive the display (default)
         --terminal   draw in this terminal instead of on the OLED
  demo   Simulated readings cycling through normal, too hot and too cold; no network
         --terminal   draw in this terminal instead of on the OLED
  check  Validate the config and print the effective settings (secrets redacted)

Options:
  -c, --config PATH   Config file [env: CLIME_MONITOR_CONFIG]
                      [default: /etc/clime-monitor/config.toml]
```

`demo` runs a one-minute cycle from about −2 °C to 38 °C against limits of 5 °C and 30 °C, so both
alerts show up. Use it to check the OLED wiring before setting up the network.

Log verbosity is set by `RUST_LOG` (default `info`; for example `RUST_LOG=debug` logs every
message received). With `--terminal`, logging is off unless `RUST_LOG` is set, so log lines don't
scroll the preview away.

## Configuration reference

The config is TOML. Unknown keys are rejected, so typos are caught by `clime-monitor check`.
See [`deploy/config.example.toml`](deploy/config.example.toml) for a commented template.

Minimal config:

```toml
[tailscale]
auth_key = "tskey-auth-..."

[mqtt]
broker_address = "100.64.0.1"
topic_prefix = "climed/greenhouse"

[thresholds]
temp_max_c = 30.0
temp_min_c = 5.0
```

### `[monitor]`

| Key | Default | Description |
|---|---|---|
| `name` | `"clime-monitor"` | Tailnet hostname and MQTT client ID. 1–63 lowercase letters, digits or `-` |

### `[tailscale]` (optional)

Include this section to join the tailnet in-process. Leave it out to use the OS network.

| Key | Default | Description |
|---|---|---|
| `auth_key` | — | Auth key (`tskey-auth-...`). Used only for first registration, or if the stored identity has expired |
| `state_file` | `tailscale_state.json` next to the config | Where the node's keys are kept. Must survive reboots, or the Omega registers as a new node each boot |
| `hostname` | `monitor.name` | Requested tailnet hostname |
| `tags` | `[]` | ACL tags to request, e.g. `["tag:display"]`. The auth key must allow them |
| `ephemeral` | `false` | Register as an ephemeral node |
| `control_url` | Tailscale's | Alternate control server, e.g. headscale |

### `[mqtt]`

| Key | Default | Description |
|---|---|---|
| `broker_address` | **required** | Broker host. With `[tailscale]` this must be a tailnet IP (`100.x.y.z`) |
| `port` | `1883` | Broker port (plain MQTT; TLS isn't supported, but tailnet traffic is already encrypted by WireGuard) |
| `topic_prefix` | **required** | The climed device to watch: climed's own `mqtt.topic_prefix`, which is `climed/<device.name>` by default. No wildcards |
| `client_id` | `monitor.name` | MQTT client ID. Must be unique on the broker |
| `username`, `password` | none | Broker credentials |
| `keep_alive_secs` | `60` | MQTT keep-alive (5–65535). A ping is sent after half of this with no traffic |

### `[display]`

| Key | Default | Description |
|---|---|---|
| `i2c_bus` | `0` | I2C bus (`/dev/i2c-N`). The Omega2's expansion header is bus 0 |
| `i2c_address` | `0x3c` | SSD1306 address of the OLED Expansion |
| `contrast` | `143` | Brightness, 0–255. Lower values reduce OLED burn-in |
| `rotate_180` | `false` | Flip the image if the dock is mounted upside down |
| `stale_after_secs` | `300` | Mark the reading as stale after this long without telemetry. climed publishes every 60 s by default |
| `units` | `"celsius"` | `"celsius"` (`"c"`) or `"fahrenheit"` (`"f"`). Affects the screen only; climed always reports °C |

### `[thresholds]` (optional)

| Key | Default | Description |
|---|---|---|
| `temp_max_c` / `temp_max_f` | none | Alert "too hot" above this, in °C or °F (set one, not both) |
| `temp_min_c` / `temp_min_f` | none | Alert "too cold" below this, in °C or °F (set one, not both) |
| `hysteresis_c` | `0.5` | How far back inside a limit the temperature must return before the alert clears |
| `climed_alerts` | `true` | Also alert when climed raises `temp_high`/`temp_low`, using **climed's** thresholds. The banner then quotes climed's limit, marked `climed` (e.g. `TOO HOT >86.0°F climed`). Set `false` to alert only on the limits above |

## MQTT topics

The monitor subscribes at QoS 0 to three topics under `<prefix>` (`mqtt.topic_prefix`). It never
publishes, so a read-only broker ACL on `climed/#` is enough.

| Topic | Used for |
|---|---|
| `<prefix>/telemetry` | `temperature_c` and `humidity_pct` (other fields are ignored) |
| `<prefix>/status` | climed's retained online/offline status, shown as `sensor offline` |
| `<prefix>/alert/temp_high/{raised,cleared}`, `<prefix>/alert/temp_low/{raised,cleared}` | climed's alerts. Humidity and `sensor_offline` alerts are ignored |

A malformed payload is logged and skipped. It doesn't break the connection.

## Network modes

| | `[tailscale]` present | No `[tailscale]` section |
|---|---|---|
| Path to the broker | Embedded tailnet node | OS network |
| `broker_address` | Tailnet IP (no MagicDNS in tailscale-rs yet) | Any hostname or IP |
| Use for | Reaching a broker anywhere on your tailnet | A broker on the same LAN |

`cargo build --no-default-features` (or `./scripts/build-omega.sh --no-default-features`) leaves
tailscale-rs out entirely, for a much smaller binary that only uses the OS network.

## Tailnet access rules

If your [tailnet policy](https://tailscale.com/kb/1018/acls) still allows everything, skip this.
Otherwise the monitor needs to reach the broker. tailscale-rs doesn't track connections yet, so
the broker also needs a grant back to the monitor's ephemeral ports. For example, with the monitor
tagged `tag:display` and the broker tagged `tag:mqtt`:

```json
"tagOwners": {
  "tag:display": ["autogroup:admin"]
},
"grants": [
  { "src": ["tag:display"], "dst": ["tag:mqtt"],    "ip": ["tcp:1883"] },
  { "src": ["tag:mqtt"],    "dst": ["tag:display"], "ip": ["tcp:49152-65535"] }
]
```

Create the auth key with `tag:display` and pre-approval, then set `tags = ["tag:display"]` in the
config.

## Development

```sh
cargo test                                         # unit tests (no hardware or network)
cargo clippy --all-targets
cargo run -- demo --terminal                       # preview the screen with simulated data
cargo run -- --config config.toml run --terminal   # real MQTT, drawn in the terminal
```

The terminal preview draws the exact 128×64 framebuffer the OLED would get, using half-block
characters. A local broker is handy for testing:

```sh
docker run -d --rm --name mq -p 1883:1883 eclipse-mosquitto:2 mosquitto -c /mosquitto-no-auth.conf
docker exec mq mosquitto_pub -t climed/greenhouse/telemetry \
  -m '{"temperature_c":31.6,"humidity_pct":41.2,"pressure_hpa":1010}'
```

### Project layout

| Path | Contents |
|---|---|
| `src/main.rs` | CLI, logging, signal handling |
| `src/app.rs` | Wiring: network task, reconnect loop, display thread, demo mode |
| `src/config.rs` | Config loading, defaults and validation |
| `src/mqtt.rs` | Minimal MQTT 3.1.1 subscriber over any async byte stream |
| `src/state.rs` | Message parsing, the display `Snapshot`, threshold evaluation with hysteresis |
| `src/ui.rs` | Screen layout and alert animation |
| `src/display.rs` | Framebuffer, SSD1306 OLED output, terminal preview |
| `src/tailnet.rs`, `src/transport.rs` | Embedded tailscale-rs node and transport selection (shared with climed) |
| `scripts/build-omega.sh`, `scripts/Dockerfile.omega` | Soft-float cross build for the Omega |
| `deploy/` | Example config and OpenWrt procd init script |

## Troubleshooting

| Symptom | Check |
|---|---|
| `cannot open display` in the log | `ls /dev/i2c-0` and `i2cdetect -y 0` (should show `3c`). Make sure the OLED Expansion is seated |
| Blank screen, no errors | Lower `contrast` may be too dim; try `255`. Run `clime-monitor demo` to rule out the network |
| Image upside down | Set `display.rotate_180 = true` |
| Link dot blinks forever (`connecting...`) | Tailnet setup failing: check `logread -e clime-monitor` for auth or control-server errors, and that the Omega's clock is correct (TLS needs it; `date`, `ntpd`) |
| `node is not authorized` | The auth key expired or was already used. Make a new key, or approve the node in the admin console |
| ✕ link (`broker unreachable`) | Wrong `broker_address` (must be a tailnet IP in tailnet mode), broker down, or missing ACL grants (see [Tailnet access rules](#tailnet-access-rules)) |
| `waiting for data` | Connected, but nothing has arrived on `<prefix>/telemetry`. Check `topic_prefix` matches climed's, and the broker ACL lets the monitor read it |
| `STALE` | climed stopped publishing, or its interval is longer than `stale_after_secs` |
| Alert at a temperature inside your limits, banner says `climed` | climed's own thresholds are tighter. Change them in climed's config, or set `thresholds.climed_alerts = false` |
| Alert doesn't show after a restart | climed's alerts aren't retained. Set `[thresholds]` (see [What triggers the alert](#what-triggers-the-alert)) |
| `Illegal instruction` on the Omega | The binary wasn't built by `scripts/build-omega.sh` and contains hard-float code |
| Registers as a new node every boot | `state_file` isn't on persistent storage, or isn't writable |

## Known limitations

- Watches one climed device. Run a second instance with a different config to watch another.
- tailscale-rs has no MagicDNS, so the broker must be given by tailnet IP.
- No MQTT over TLS. Use the tailnet, which encrypts traffic.

## Roadmap

Everything above the screen is plain Linux code (network, MQTT, alert state, config), and
the UI draws into a 128×64 framebuffer that a pluggable output (`Screen` in
`src/display.rs`) puts on a device. So most of these ideas are a new output or a new build target
rather than a rewrite.

### Raspberry Pi

- [ ] **Pi + SSD1306 OLED.** Should already work: set `display.i2c_bus = 1` and enable I2C with
      `raspi-config`. Still to do: a Pi build script (aarch64/armv6 musl, without the Omega's
      soft-float workarounds), a systemd unit (adapt climed's), and docs.
- [ ] **Other OLED controllers.** Add an SH1106 output (common 1.3" panels) with the `sh1106`
      crate, selected by a new `display.driver` setting.
- [ ] **Larger or colour panels** (e.g. SSD1351 128×128, SSD1322 256×64). Needs either the
      128×64 layout centred or scaled, or a layout for the new size.

### HDMI

- [ ] **Linux framebuffer output** (`/dev/fb0`). Scale the 128×64 image up to the screen and add
      colour (e.g. red while alerting). No desktop needed; works on Pi OS Lite.
- [ ] **Full-resolution HDMI layout.** Large anti-aliased digits, colour alerts, and perhaps a
      short temperature history graph. It would reuse the same network, MQTT and alert code.
- [ ] *(Maybe)* A GUI toolkit front end (Slint or egui) for a more polished look, at the cost of
      a graphics stack and redoing the drawing code.

### Other ideas

- [ ] Watch several climed devices (`climed/+`) on one screen, rotating between them or showing
      the most recent.
- [ ] Clean MQTT `DISCONNECT` on shutdown.
- [ ] Optional periodic pixel shift to reduce OLED burn-in.

## License

[MIT](LICENSE)
