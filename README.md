# PingWatch

A small network monitor for Windows and macOS. It pings Google, Cloudflare, your router and the devices on your ISP's route once a
second, keeps the history, and says where a problem most likely is.

- **Outages and packet loss** are judged over the last 60 seconds, **ping spikes** over the last 10 minutes.
- The router is the baseline: it only gets the blame for spikes it shares with the internet, or has on its own.
- **Tailscale exit node:** switching one on or off starts a new normal, so the extra latency isn't reported as a spike.
  Hop pings and the daily route check pause while it is on.
- **Past the exit node:** on Windows, if a split tunnel app (such as Waypoint with per-program routing on) lets traffic leave from
  your normal adapter, pings, the route check and the DNS check go that way, as if no exit node were on.
- Route, DNS, bandwidth and Wi-Fi charts, a Windows tray or macOS menu bar icon, and history for up to a year.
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

**macOS.** Download `PingWatch-macOS-arm64.zip` for Apple silicon or `PingWatch-macOS-x86_64.zip` for Intel from
the [latest release](https://github.com/JustSad42/pingwatch/releases/latest). Extract `PingWatch.app`, move it to
Applications, and open it. The app targets macOS 11 or later. This build is ad hoc signed and has no Apple
notarization. If Gatekeeper prompts on first launch, see [Apple's instructions for opening a trusted app](https://support.apple.com/en-us/102445).

PingWatch starts with the Mac's default IPv4 gateway as the router. You can change it in Settings. History
and settings live in `~/Library/Application Support/PingWatch`. Close the window to keep monitoring in the
menu bar, or use the menu bar icon to reopen the window, enable Open at Login, or quit. macOS may withhold
the Wi-Fi network name for privacy.

**Windows.** Download `PingWatch.exe` from the latest release, put it in a folder you can write to, and run it.
It keeps its data in a `data` folder beside it. Set your router's address under Settings (default `192.168.100.1`).

## Updates

On macOS, use the download link in Settings to get the latest app. On Windows, PingWatch checks GitHub every
6 hours, verifies the download against the release's SHA-256 and installs it while the window is closed.
Turn that off, or check by hand, under Settings ? Updates.

## Build and release

Run `cargo test` and `cargo build --release` on Windows or macOS. The macOS build requires the Xcode Command Line
Tools.

To publish a version, run `.\release.ps1 2.4.0 "What changed"` on Windows. The tag triggers the Release workflow,
which publishes the Windows executable and both macOS ZIPs with their SHA-256 checksums after all builds and tests pass.
The workflow can also be run manually from the default branch to publish the version set in Cargo.toml.
