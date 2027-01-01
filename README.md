# Picket

<img src="assets/icon-readme.png" width="96" alt="Picket icon">

Desktop icon groups for Windows, with smooth scrolling. I used a
desktop grouping app for years and my only real complaint was the
scroll — stepped and janky on a high-refresh monitor. Picket
scrolls like it should: pixel-smooth with momentum, paced by your
display. Optimized for 60 FPS and up — on high-refresh monitors
(120/144/165 Hz) scrolling and animations run at the full refresh
rate, not capped at 60.

Free and open source (GPL-3.0).

## What it does

- Pickets pinned to the desktop, with titles, tabs, and pages
- Folder portals (live view of a folder)
- Rules that route new desktop icons into pickets by type, name,
  target, time, or size
- Rollup, peek (Win+Space), optional quick-hide
- Drag to move with magnetic snapping (edge glow shows where it
  lands), drag any edge or corner to resize
- Pin a picket open, lock it in place (bottom pull handle still
  resizes height), touch scrolling for streamed desktops
- Same screen proportions at any resolution/DPI, so layouts hold
  up local or over Parsec
- Title bar height slider (28-72px, text and icons scale with it)
- Recycle Bin icon with full/empty artwork and an item-count badge
- Frosted black acrylic, tint, and icon size settings
- Daily backups (last 7 kept) of layout, settings, rules, and
  customization; restore from settings
- Import from a backup file
- Multi-monitor aware, tray icon
- Server mode (tray toggle, off by default): low-power polling, no animations, widgets paused, near-idle while locked
- Automatic updates: checks on launch and periodically in the tray, downloads and verifies in the background, restarts itself — waits out a fullscreen game or a drag. Same-version patches count too, and a build that crashes on launch rolls back. Manual Check / Reinstall buttons in Settings.
- Optional Homestead widget picket (weather, thermostat, car, mini camera preview)

## Screenshots

![Desktop with pickets rolled up](docs/screenshots/desktop.png)

![Desktop with pickets expanded](docs/screenshots/desktop-pickets-open.png)

|  |  |
| --- | --- |
| ![Welcome](docs/screenshots/picket-settings-welcome.png) | ![Personalization](docs/screenshots/picket-settings-personalization.png) |
| ![Folder Portals](docs/screenshots/picket-settings-folder-portals.png) | ![Peek](docs/screenshots/picket-settings-peek.png) |
| ![Hide](docs/screenshots/picket-settings-hide.png) | ![Rollup](docs/screenshots/picket-settings-rollup.png) |
| ![Tabs](docs/screenshots/picket-settings-tabs.png) | ![Pages](docs/screenshots/picket-settings-pages.png) |
| ![Rules](docs/screenshots/picket-settings-rules.png) | ![Layout](docs/screenshots/picket-settings-layout.png) |
| ![About](docs/screenshots/picket-settings-about.png) |  |

## What's new

**v1.3.0** — Patched 2027-01-01: the Homestead car section labels data older than 30 minutes stale (report time and DroneMobile check time named), dims the voltage/cabin gauges, and prefixes lock/engine facts with "As of …" so old driving data no longer reads as current. Earlier patch 2026-12-31: updates now download a small delta against the cached previous installer when one matches, verified by hash with a full-download fallback, and CI builds use exact-key caches with a weekly cold build. Earlier patches:  idle pickets pause Homestead polling, feed updates rebuild only the live widget picket, camera preview fetches JPEG frames instead of full snapshots, stale badges after sleep, icon cache keyed on file timestamps, Send/Save log, and antivirus hardening (version info, Startup shortcut instead of a Run key). Older notes are on the [Releases page](https://github.com/shawnrodis/Picket/releases).

## Install

Download `Picket-Setup-*.exe` from the
[latest release](https://github.com/shawnrodis/Picket/releases/latest)
and run it. Unsigned personal project — SmartScreen may warn
("More info" -> "Run anyway").

First run: open Settings, hit "Import from a backup file"
to bring your pickets over, or add your own.

## Homestead widgets

Picket can show a Homestead picket with weather, thermostat, car,
and a mini camera preview. It reads from the Homestead app running
on the same PC — there is no cloud link between them.

Setup:

1. Run Homestead on this PC and sign in there as usual.
2. In Picket Settings, turn on **Enable Homestead widgets**.
3. Click **Add Homestead widget picket** (or right-click the
   desktop and choose it).
4. Pin it open with the titlebar pin if you want it to stay expanded.

How it works: Homestead serves a small snapshot on this
computer only at `http://127.0.0.1:18780/widgets`. Picket polls it
for weather/thermostat/car/camera data. No passwords, camera
addresses, or stream URLs are in that snapshot, and nothing leaves
the PC. If Homestead isn't running, the picket just says so and
fills in when it starts. Camera quality and frame rate in the
picket match Homestead's options (**12 fps** default or
**Native**) and stay in sync both ways - change either app and
the other follows.

## Donations

Free and open source, and staying that way. Donations are optional,
any amount, none expected.

- **Venmo:** [@Shawn-Rodis](https://venmo.com/u/Shawn-Rodis)
- **Cash App:** [$ShawnRodis](https://cash.app/$ShawnRodis)

## License

GPL-3.0, see [LICENSE](LICENSE).
