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
- Import from a Picket or Fences backup (auto-picks the newest
  across both folders, or choose a file)
- Multi-monitor aware, tray icon
- Server mode (tray toggle, off by default): low-power polling, no animations, widgets paused, near-idle while locked
- Automatic updates: Picket checks on launch and every few minutes while running in the tray, downloads and verifies in the background, then restarts itself — it waits out a fullscreen game or a drag. Same-version patches count too, and a build that crashes on launch rolls back. Manual Check / Update now / Reinstall buttons are there if you want them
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

- **Patched 2026-12-30 (v1.3.0):** the Homestead feed no
  longer writes a log line on every 2-second poll — successes
  fold into a 5-minute heartbeat (poll count, 200/304 split,
  snapshot age average/max), while failures and recoveries
  still log immediately. Background update checks also defer
  to Launching Reality when its published fleet state is
  fresh and already covers Picket, instead of every app
  asking GitHub on its own; manual checks and opening
  Settings still check directly, and without Launching
  Reality nothing changes. The deferral also follows
  Launching Reality's macOS state move to Application
  Support, with Documents only as a fallback there;
  Windows is unchanged. Same v1.3.0, installer replaced
  in place.

- **Patched 2026-12-28 (v1.3.0):** I hardened Picket
  against antivirus false positives after Defender
  quarantined a sibling app. Picket.exe and the installer
  now carry a proper version resource (product, publisher,
  version) and an asInvoker manifest instead of being
  anonymous unsigned binaries. Start with Windows is a
  visible Startup-folder shortcut now, not a registry
  Run-key value rewritten on every launch (the old value
  is removed on upgrade), and it is only rewritten when
  it actually changes. The startup OS-version probe reads
  the registry directly instead of spawning reg.exe four
  times, and the GPU probe uses DXGI instead of a hidden
  PowerShell WMI query. Downloaded update installers and
  the update helper live in LocalAppData\\Picket\\updates
  under their real names instead of Temp. The log now
  records autostart/persistence outcomes, the installer
  cache location, and a clear warning if the window exe
  goes missing beside the host (what a quarantine looks
  like from inside). Diagnostics also save to Downloads
  like crash reports do: a timestamped
  Picket-diagnostics-…log copy is written automatically
  (at most once a day per cause) when the window exe is
  missing or an update install fails, and Settings →
  About has Save log to Downloads for a manual copy —
  sanitized and bounded either way. No feature removed;
  same v1.3.0,
  installer replaced in place.

- **Patched 2026-12-28 (v1.3.0):** diagnostics.log is now
  hard-bounded at 1 MiB with one backup (the old backup is
  deleted before rotating — renaming over it failed on
  Windows, so the log could grow unbounded after the first
  rotation), and every writer including the update helper
  rotates. Identical repeated lines throttle to a count,
  the session-start line names whether the host is elevated,
  window processes log their exit code on shutdown, and a
  long tray/server session logs an hourly heartbeat. Update
  checks now log the release catalog's age and when it last
  answered successfully (a failed or rate-limited check no
  longer erases that, and an unknown rate-limit reset is
  logged as unknown), a manual check during an in-flight
  check logs that it joined it instead of queueing a second
  request, and a draft/prerelease answer is refused outright.
  Check for updates, Reinstall / patch, and Update now now
  lock (disabled, with progress) from the first press or the
  start of an automatic check/download until a terminal state
  — up to date, failed, timed out, or restarting to install —
  so a double-click cannot retrigger them; a staged/deferred
  update keeps Check/Reinstall locked while Restart now stays
  available, and the unlock reason is shown and logged.
  Settings tab enters, button hits, setting hits, and host
  action outcomes are logged throttled and sanitized (names
  and keys only, never values or paths), and an unknown tab,
  action, or setting key warns as a mismatch instead of
  failing silently.

- **Patched 2026-12-27 (v1.3.0):** icons no longer all
  re-extract every ten minutes. A cached icon now carries the
  timestamp and size of the shortcut and of the file its
  artwork came from (the shortcut's target or icon file), so
  unchanged icons serve from cache and only a changed or
  replaced target re-extracts — within about half a minute
  instead of up to ten. Same icon quality and sizes, no UI
  change; the diagnostics log's icon hit/miss counts show it
  working.

- **Patched 2026-12-26 (v1.3.0):** the Homestead widget's stale
  banner now clears while Homestead sits hidden in the tray.
  The host refreshed its own stamp on every 304, so the
  stamp-bumped resend to the panel never fired and the banner
  kept the pre-hide time; sent-stamp tracking fixes that, and a
  long 304 streak now also asks Homestead to refresh in case
  upstream froze.

- **Patched 2026-12-25 (v1.3.0):** the Homestead widget now checks
  its data against system time. After sleep/hibernate it could sit
  showing last night's camera frame and weather with nothing saying
  so, and a camera fetch hung across hibernate wedged the preview.
  Stale snapshot/frame badges name the last-update time, fetches time
  out instead of wedging, resume wakes the feed immediately, and a
  stale snapshot makes Picket ask Homestead for new data
  (POST /widgets/refresh) instead of waiting for the full app to be
  opened. Needs the matching Homestead patch for the timestamp;
  older Homestead builds simply show no badge. The feed poll is
  also conditional now (ETag/304): an unchanged snapshot costs a
  header instead of the full payload. A 304 counts as confirmed-current, so unchanged-but-live data no longer trips the stale banner.

- **Patched 2026-12-24 (v1.3.0):** removed the
  remaining restart deferral. A detected update now
  downloads, verifies, installs and relaunches right away; the only remaining deferral is a fullscreen
  app (a game), where the download/staging still happen
  silently in the background and only the restart waits
  until fullscreen ends (a drag/menu/capture already in
  flight still finishes first). Note: a build installed
  before this patch still applies its old deferral to
  this one update - press Update now to install it
  immediately, after which no deferral applies.

- **Patched 2026-12-24 (v1.3.0):** the Homestead camera
  preview fetches binary JPEG frames from Homestead's new
  frame endpoint (`/widgets/camera/frame?id=&seq=`) instead
  of downloading the whole widget snapshot with a base64
  PNG at 12-30 fps; an unchanged frame is a 304 with no
  body, and the 2-second widget poll asks for
  `frames=none`. Against an older Homestead without the
  endpoint it falls back to the PNG snapshot automatically.
  Desktop rescans check the desktop folders' timestamps
  first and only list both desktops when something changed
  (plus a 5-minute safety listing) — full listings drop
  from 43,200 a day to at most 288 plus real changes, and a
  new or deleted icon still shows within one 2-second
  check.

- **v1.3.0** - Idle rendering: rolled/hidden pickets pause
  Homestead feed and camera polling (instant refresh on
  expand/hover/show), hidden settings suspends updates,
  config writes are debounced and crash-safe, icons
  invalidate on change, faster cold start, smaller
  installer.
  Automatic updates from v1.2.0 are unchanged - the launch
  check now runs about two seconds after the pickets appear
  instead of competing with first paint, then downloads,
  stages, and restarts at a quiet moment as before.
- **Patched 2026-12-24 (v1.3.0):** auto-install audit fixes.
  Download verification is now fail-closed - a release with
  no size or no SHA-256 digest is refused instead of waved
  through. A staged update found on launch now respects the
  same fullscreen deferral as any other restart instead of
  applying immediately,
  and is carried into the running host so it still applies
  untouched at the next safe moment.
- **Patched 2026-12-24 (v1.3.0):** removed the staged-rollout
  delay - no more server-first / main-PC-an-hour-later. An
  update downloads and verifies in the background as soon as
  it is detected, including during a fullscreen game (no
  window, no focus steal); only the restart/relaunch waits
  for a safe moment after the game or a drag. Manual
  Check / Update now / Reinstall
  still act immediately.
- **v1.2.0** - Fully automatic updates. Picket checks on fresh
  opening and hourly while running (brought forward on wake and
  unlock, with backoff and GitHub rate-limit respect), downloads
  and digest-verifies new releases and same-version patches in
  the background, and restarts itself at a quiet moment - deferred
  while a fullscreen game/app is running or while dragging,
  then applied at the next
  idle moment or next launch. Pickets, layout, settings, and the
  Recycle Bin spot restore exactly, all pickets together. Staged
  rollout: my server (Server mode / SERVER hostname) takes a
  build first, the main PC about an hour later, so a bad build
  never lands on both at once. Before installing, the current
  version is snapshotted; a failed install or a build that
  crashes on first launch rolls back automatically and that
  build is suppressed until a newer one appears. After an
  update, a small dismissible note shows what changed. Manual
  Check for updates / Update now / Reinstall buttons stay as a
  fallback and bypass the quiet deferrals. Every
  check/download/install/restart/rollback is logged once in
  diagnostics.log with a fleet status line (version, build,
  update fingerprint, last check result). Settings → About →
  Send log opens a prefilled GitHub issue with the newest
  sanitized log lines — you review and submit it yourself;
  nothing uploads automatically. Install v1.2.0 once by hand; after that, updates
  arrive untouched.
- **Patched 2026-12-24:** the loose Recycle Bin abides by a
  grid - drag it anywhere and on release it settles onto a
  16px grid (scaled by the monitor's DPI) anchored at its
  default bottom-left corner, always fully inside the work
  area. The default spot is unchanged: bottom-left, label
  above the taskbar. A dragged spot now persists across
  restarts and re-settles on DPI/resolution changes.
- **Patched 2026-12-23:** Recycle Bin stays fully inside the
  work area - after the badge DPI fix the taller window could
  slide under the taskbar on my server; it now clamps inside
  on startup, DPI/resolution change, and drag end. Removed
  the pointless Screenshot button from About.
- **Patched 2026-12-23:** Recycle Bin count badge no longer clips
  at high DPI (seen at 200% on my server) - the loose bin window
  now scales with its monitor's DPI like the pickets do, and the
  badge pill stays fully inside the window at any count.
- **Patched 2026-12-23:** title bars render at the same height on
  every picket in mixed-DPI setups - geometry now uses the host's
  per-monitor DPI instead of each window's possibly stale view
  scale, with matching compensation in settings.
- **v1.1.0** - Pin/keep-open toggle, Homestead mini camera
  preview (12 fps / Native), Homestead-style widget cards and
  gauges, smoother text rendering.
- **Patched 2026-12-21:** app icon is now backgroundless
  (artwork only, transparent, no tile) everywhere - exe,
  installer, shortcuts, tray, settings sidebar/About;
  icon files renamed icon4 -> icon5 to bust caches.
- **Patched 2026-12-21:** new app icon everywhere (exe,
  installer, shortcuts, tray, settings sidebar/About);
  corners fixed to transparent (no grey fill), icon files
  renamed icon3 -> icon4 to bust caches.
- **Patched 2026-12-19:** Homestead widget - gauges match the
  full app, camera quality/frame rate linked both ways, weather
  icons and hourly strip, blank title bar, neutral pin/lock
  icons, and a cleaned-up camera panel (compact header, aligned
  segmented controls, full-width contain-fit preview).
- **Patched 2026-12-19:** folder shortcuts (Startup, This PC)
  route to Folders, each icon belongs to exactly one picket, and
  old duplicates/misroutes self-heal on rescan - no Audit press
  needed.
- **Patched 2026-12-19:** right-click menus dismiss properly and
  no longer freeze the desktop or open inside Explorer windows;
  the hamburger menu auto-expands a rolled picket first; no
  leftover pill after a menu closes; empty-desktop click closes
  menus.
- **Patched 2026-12-19:** scaling is fraction-exact - bars keep
  the same screen proportions at any resolution/DPI, local or
  over Parsec. Open/close is sequenced (one finishes closing
  before the next opens, no staged flash) at 175ms.
- **Patched 2026-12-19:** Recycle Bin shows the native full
  graphic plus a count badge, opens and empties from its menu,
  and unhighlights on outside click.
- **Patched 2026-12-19:** backups cover the whole setup
  (settings, rules, per-picket options); import auto-picks the
  newest Picket/Fences backup; daily backups run across midnight
  and respect their toggle. Fresh installs start from my own
  setup: opaque black bars, 72px title bars, 56px icons, three
  rolled locked bars, Homestead widgets on.
- **Patched 2026-12-19:** drag-down-to-expand and the locked
  picket pull handle work again; idle CPU trimmed for 24/7
  running; silent update no longer uses a batch file, and the
  banner Update button installs directly with progress shown.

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

## Install

Download `Picket-Setup-*.exe` from the
[latest release](https://github.com/shawnrodis/Picket/releases/latest)
and run it. Unsigned personal project — SmartScreen may warn
("More info" -> "Run anyway").

First run: open Settings, hit "Import from a backup file"
to bring your pickets over, or add your own.

## Donations

Free and open source, and staying that way. Donations are optional,
any amount, none expected.

- **Venmo:** [@Shawn-Rodis](https://venmo.com/u/Shawn-Rodis)
- **Cash App:** [$ShawnRodis](https://cash.app/$ShawnRodis)

## License

GPL-3.0, see [LICENSE](LICENSE).
