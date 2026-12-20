# Picket

<img src="assets/icon2.png" width="96" alt="Picket icon">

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
- Lock pickets in place, touch scrolling for streamed desktops,
  per-resolution layouts
- Frosted black acrylic, tint, and icon size settings
- Daily backups (last 7 kept) of layout, settings, and customization; restore from settings
- Import a layout, settings, and customization from a backup file (XML)
- Multi-monitor aware, tray icon
- Optional Homestead widget picket (weather, thermostat, car, mini camera preview)

## What's new

- **v1.1.0 patched again 2026-12-19** — Homestead widget camera panel cleanup matching Homestead: compact header, quality/frame-rate as aligned segmented controls instead of mismatched chips, tighter spacing, preview full card width contain-fit (never cropped).

- **v1.1.0 patched again 2026-12-19** — folder shortcuts route to Folders now: the Folders rule only matched real directories, so shortcuts to folders (Startup) and shell locations (This PC) fell through to ProgramShortcuts and landed in Programs. Shortcut targets are resolved through the shell (folder target, `::{CLSID}`/`shell:` target, or a folder PIDL), program shortcuts exclude folder shortcuts, each desktop icon is assigned to exactly one picket (rule target wins over stale manual membership, so Startup no longer shows in both Programs and Folders; a deliberate drag elsewhere is still kept), existing duplicates/misroutes self-heal on the next desktop rescan after updating (no Audit press needed), and "Apply rules now" re-sorts icons already filed in the wrong picket.
- **v1.1.0 patched again 2026-12-19** — the Homestead widget's camera preview is slightly smaller and centred so it doesn't dominate the card, with a bit more breathing room around the weather/thermostat cards; unchanged frames are no longer re-decoded.

- **v1.1.0 patched again 2026-12-19** — the title-bar pin icon is a neutral color now too, like the lock beside it, instead of the purple accent; pinned vs unpinned reads from fill and opacity (solid white pin vs dim outline), not hue.
- **v1.1.0 patched again 2026-12-19** — the Homestead widget's weather card now shows condition icons matching the full Homestead tile (sun/moon, cloud, rain, snow, storm — painter-drawn, same colours) with the condition label and an hourly strip, fed by the condition code and hourly forecast Homestead's snapshot now carries; the widget picket's title bar no longer says "Homestead" (controls unchanged).
- **v1.1.0 patched again 2026-12-19** — right-clicking empty desktop no longer freezes everything until Ctrl+Alt+Del: the mouse hook swallowed only the right-button release, so Explorer saw the press, took mouse capture for a possible right-drag, and never got the release that would give capture up, while Picket's modal menu loop fought it for input. The hook now swallows the press too (Explorer sees neither half of a right-click Picket replaces; the draw-a-fence gesture still works and no longer pops the menu after), and a watchdog cancels any menu that fails to take foreground instead of letting its modal loop wedge the desktop; the diagnostics log now also records menu attach/Alt-fallback/watchdog state.
- **v1.1.0 patched again 2026-12-19** — the Recycle Bin's native full graphic (paper inside) actually shows now, alongside the count badge: the full/empty artwork is resolved the way Explorer resolves it (the DefaultIcon full/empty values, then the shell stock icons), instead of a shell path that silently fell back to the empty-bin icon for both states; the icon cache key changed so the stale empty PNG cached by the earlier build is not served for a full bin.
- **v1.1.0 patched again 2026-12-19** — the Recycle Bin shows when it has stuff in it: the shell's full/empty icon variant plus an item-count badge (hidden when empty), queried at most every 5 seconds and refreshed right after Empty, so idle CPU stays where it was.
- **v1.1.0 patched again 2026-12-19** — new-user defaults now match my full setup from my exported backup: fully opaque black bars and title bars, 72px title bars, 56px icons on the three starter bars, Homestead widgets on, and rules routing documents/images/media/downloads to Files & Documents (personal icon paths not included; existing installs keep their settings).
- **v1.1.0 patched again 2026-12-19** — the title-bar lock icon is a neutral color now instead of the purple accent, so it sits well on any wallpaper; locked vs unlocked reads from fill and opacity (solid white lock vs dim open outline), not hue.
- **v1.1.0 patched again 2026-12-19** — right-clicking inside File Explorer no longer opens Picket's desktop menu instead of Explorer's: the mouse hook treated any SHELLDLL_DefView as the desktop, but Explorer folder windows contain one too; it now requires the root window to be the actual desktop (Progman/WorkerW), which also stops empty clicks in Explorer from collapsing pickets.
- **v1.1.0 patched again 2026-12-19** — backups now cover the whole setup: exported and daily backups include all settings/customization and rules plus per-picket lock/pin/sort/icon-size/opacity/tint/exclusions, and importing a Picket backup restores them (old layout-only backups and Fences backups still import as before); first-run defaults now match my own setup — three rolled, locked bars edge-to-edge across the top (Programs / Files & Documents / Folders) and 72px title bars.
- **v1.1.0 patched again 2026-12-19** — idle CPU trimmed for 24/7 running: the host rebuilt every picket's state JSON about 7 times a second (stat-ing every desktop item per picket each time); state now rebuilds only when something it contains actually changes, with a 2s safety refresh, desktop/portal scans use directory-entry file types instead of per-file stats, sort keys are computed once, and the Settings backup list is cached instead of rescanning folders on every build.
- **v1.1.0 patched again 2026-12-19** — the vertical pull handle works on position-locked pickets too: lock pins position and width, but the bottom edge stays live for height-only resize (with a visible grip on hover), instead of the handle vanishing entirely on locked bars.
- **v1.1.0 patched again 2026-12-19** — drag-down-to-expand repaired: resize now starts on press instead of after pan slop (which lost to the titlebar move drag on a rolled picket and to icon-grid scrolling when expanded), the titlebar no longer treats its bottom resize strip as a move/tap, and hover-collapse stands down while a resize drag is active; clicking empty desktop now also closes an open hamburger menu.
- **v1.1.0 patched again 2026-12-19** — leftover empty pill in the title bar after closing the hamburger menu, sometimes: the picket could collapse while the menu's exit animation was still painting, clipping its remnant into the title bar. Collapse now waits for the menu to settle (and never shrinks under an open menu), with forced clean repaints after menu close and after collapse; diagnostics log records menu open/close/settle and collapse cleanup; title bar text and icons now scale with the Title bar height setting.
- **v1.1.0 patched again 2026-12-19** — the Welcome banner's Update now button installs the offered build directly (it re-checked first and could silently do nothing, with its status below the fold; the banner now shows progress/failure itself), and closing a menu/picket no longer leaves an empty pill/blob behind the title bar (the rounded window region now stays matched to the final size instead of being cleared, with a clean repaint on close); new global Title bar height slider in Personalization (28–72px, all pickets, default 34); "Import from a backup file" now auto-picks the newest backup across both the Fences and Picket backup folders (and says which it used), and daily auto backups (most recent 7, on by default) now also run while the app stays open across midnight and respect their toggle.
- **v1.1.0 patched again 2026-12-19** — the hamburger (and title-bar right-click) menu auto-expands a rolled picket first and waits for the reveal to finish, so the full menu always shows instead of clipping to the title bar.
- **v1.1.0 patched again 2026-12-19** — right-click menus actually dismiss now: the menu owner window takes foreground properly (outside click / Esc closes it; it no longer stays stranded), menus run on their own thread so the host never blocks behind one, and the Recycle Bin opens again (Explorer resolves the shell location) with right-click Open / Empty working; scaling is fraction-exact: bars edge-to-edge at the reference resolution keep the same screen proportions (x/width fractions, y/height fractions) at every other resolution; diagnostics log now records scaling decisions, resolution/layout keys, ui_scale, menu open/dismiss (foreground, deactivation, duration), and Recycle Bin events; the bin unhighlights when you click empty desktop or another window; idle optimizations: resolution check 2/s, state rebuilds throttled, portal listings cached, icon disk cache pruned, hover no longer relayouts the whole picket.
- **v1.1.0 patched again 2026-12-19** — scaling repair: per-resolution layouts saved by the earlier broken scaling are cleared once and re-derived, the layout key uses the stable primary monitor size (not the work area), the authored resolution persists across restarts so an update relaunch under Parsec still scales, and rolled title-bar height in overlap math now includes the UI scale; desktop and Recycle Bin right-click menus are native menus owned by Picket (the desktop menu was owned by Explorer's window and could freeze input; the bin menu clipped and never closed); open/close animation 220ms to 175ms so switching waits less.
- **v1.1.0 patched again 2026-12-19** — open/close sequencing actually enforced: the host now arbitrates switching between pickets, the previous picket collapses immediately (hover grace cancelled) and the next one only starts opening after the closing animation reports done; geometry and clip region change in one atomic native call and content pre-lays-out at full height, so no staged flash/build/relayout steps; icon grids pre-render while rolled, thumbnails/camera decode at display size, and a 90ms hover-intent dwell stops drive-by opens.
- **v1.1.0 patched again 2026-12-19** — consistent scaling at any resolution/DPI (Parsec): layout memory keys on the primary work area (not the multi-monitor virtual desktop), and resolution changes scale picket geometry and the whole UI (title bars, text, icons, widgets) by one uniform factor, so everything keeps its screen fraction local or over Parsec.
- **v1.1.0 patched again 2026-12-19** — open/close animation repaired (removed a vertical squash that distorted content; back to the original timing and curve, sequencing kept).
- **v1.1.0 patched again 2026-12-19** — silent update no longer uses a self-deleting batch file (cmd showed "The batch file cannot be found." and left a console open); a helper copy of the app now waits, installs, and relaunches.
- **v1.1.0 patched 2026-12-19** — Homestead gauges now match the full app exactly (voltage zones/curve, temperature gradient, setpoint marker); camera frame rate and quality are linked with Homestead both ways, per camera; update-check status no longer hangs on "Checking..."; lock icon on the Lock position menu item and a lock shortcut button on each picket title bar (always visible, state differs); smoother open/close animation, and a closing picket finishes before another starts opening, and the whole picket animates as one unit (no staged element closing).
- **v1.1.0** — Pin/keep-open toggle on pickets (titlebar pin + menu), Homestead mini camera preview with 12 fps / Native frame-rate options (12 fps default, same as Homestead), Homestead-style widget cards/gauge, smoother text rendering.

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
fills in when it starts. Camera frame rate in the picket matches
Homestead's options: **12 fps** (default) or **Native**.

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
