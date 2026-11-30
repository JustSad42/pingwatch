# PingWatch

A small Windows network monitor. It pings Google, Cloudflare, your router and the devices on your ISP's route once a
second, keeps the history, and says where a problem most likely is.

- **Outages and packet loss** are judged over the last 60 seconds, **ping spikes** over the last 10 minutes.
- The router is the baseline: it only gets the blame for spikes it shares with the internet, or has on its own.
- **Tailscale exit node:** switching one on or off starts a new normal, so the extra latency isn't reported as a spike.
  Hop pings and the daily route check pause while it is on.
- **Past the exit node:** if a split tunnel app (such as Waypoint with per-program routing on) lets traffic leave from
  your normal adapter, pings, the route check and the DNS check go that way, as if no exit node were on.
- Route, DNS, bandwidth and Wi-Fi charts, a tray icon, and history for up to a year.
- The packet loss chart appears only when the shown range has a lost ping. The page reflows to fit the window at any
  text size; on a wide window that isn't zoomed in, ping and loss sit side by side.

![PingWatch: the diagnosis banner, current ping to Google, Cloudflare and the router, and the ping chart with spikes](docs/screenshots/overview.png)

## Reading the window

1. **The banner** says where a problem most likely is, in one sentence.
2. **The cards** show the current ping, average, jitter, loss and spikes for each host. Click a host chip to show only that one.
3. **The charts** cover the range you pick at the top (5 minutes to 7 days, or your own).

![Packet loss per host and the ping to each device on the ISP route](docs/screenshots/packet-loss-and-route.png)

<sub>The measurements and addresses in these pictures are made up.</sub>

## Install

Download `PingWatch.exe` from the [latest release](https://github.com/JustSad42/pingwatch/releases/latest), put it in a
folder you can write to, and run it. It keeps its data in a `data` folder beside it. Set your router's address under
Settings (default `192.168.100.1`).

## Updates

PingWatch checks GitHub every 6 hours, verifies the download against the release's SHA-256 and installs it while the
window is closed. Turn that off, or check by hand, under Settings → Updates.

## Build and release

`cargo test` and `cargo build --release` on Windows. To publish a version: `.\release.ps1 2.4.0 "What changed"`
(the GitHub workflow builds the exe and its checksum from the tag).
