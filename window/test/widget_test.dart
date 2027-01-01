import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:picket_window/main.dart';

void main() {
  sendLogTests();
  test('staleness check uses system time, not poll cadence', () {
    final now = DateTime(2026, 12, 25, 10, 54);
    // Pre-hibernate frame from last night: stale.
    expect(isStaleAt(DateTime(2026, 12, 24, 20, 0), now, kFrameStaleAfter),
        isTrue);
    expect(isStaleAt(now.subtract(const Duration(seconds: 5)), now,
        kFrameStaleAfter), isFalse);
    expect(isStaleAt(null, now, kFeedStaleAfter), isFalse);
    expect(clockLabel(DateTime(2026, 12, 24, 20, 0)), '8:00 PM');
    expect(clockLabel(DateTime(2026, 12, 25, 0, 5, 9), seconds: true),
        '12:05:09 AM');
  });

  test('car data stale after 30 min, label names both clocks', () {
    final now = DateTime(2027, 1, 1, 18, 29);
    int ms(DateTime d) => d.millisecondsSinceEpoch;
    expect(carDataStale(null, now), isTrue);
    expect(carDataStale(ms(now.subtract(const Duration(minutes: 29))), now),
        isFalse);
    // The mismatch: 1 hr-old driving data is stale.
    final updated = ms(now.subtract(const Duration(hours: 1)));
    final fetched = ms(now.subtract(const Duration(minutes: 11)));
    expect(carDataStale(updated, now), isTrue);
    final label = carDataLabel(updated, fetched, now);
    expect(label, startsWith('⚠ Stale — car last reported 5:29 PM'));
    expect(label, contains('(1 hr ago)'));
    expect(label, contains('checked DroneMobile 6:18 PM'));
    expect(carAsOfPrefix(updated, now), 'As of 5:29 PM: ');
    expect(carAsOfPrefix(ms(now), now), '');
  });

  test('wheel spring settles without overshoot at any refresh rate', () {
    for (final hz in <int>[60, 165, 240]) {
      final chase = WheelChase(300);
      var x = 0.0;
      var frames = 0;
      while (!chase.settled && frames < hz * 2) {
        x = chase.step(x, 1 / hz);
        expect(x, lessThanOrEqualTo(300));
        frames++;
      }
      expect(chase.settled, isTrue);
      expect(x, 300);
      // Settles in well under half a second at every rate.
      expect(frames / hz, lessThan(0.5));
    }
  });

  test('wheel spring velocity is continuous across retargets', () {
    final chase = WheelChase(100);
    var x = 0.0;
    var prevStep = 0.0;
    for (var i = 0; i < 10; i++) {
      final next = chase.step(x, 1 / 165);
      prevStep = next - x;
      x = next;
    }
    final vBefore = chase.velocity;
    chase.retarget(100, 10000, feedForward: false); // wheel tick
    // Wheel ticks never kick velocity (that sawtooth was the
    // stutter); the spring accelerates smoothly instead.
    expect(chase.velocity, vBefore);
    final next = chase.step(x, 1 / 165);
    expect(next - x, lessThan(prevStep * 2 + 2));
  });

  testWidgets('picket renders titlebar and items from host state',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(420, 320);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);

    final host = Host();
    host.state.value = <String, dynamic>{
      'type': 'state',
      'fence': <String, dynamic>{
        'id': 1,
        'title': 'Programs',
        'x': 0,
        'y': 0,
        'w': 420,
        'h': 320,
        'rolled_up': false,
        'active_tab': 0,
        'sort': 'Name',
        'list_view': false,
        'icon_size': null,
        'opacity': null,
        'tint': null,
        'locked': false,
        'tabs': <dynamic>[
          <String, dynamic>{'title': 'Programs'},
        ],
      },
      'items': <dynamic>[
        <String, dynamic>{
          'name': 'Alpha.txt',
          'path': r'C:\Users\test\Desktop\Alpha.txt',
          'icon': '',
          'is_dir': false,
        },
        <String, dynamic>{
          'name': 'Games',
          'path': r'C:\Users\test\Desktop\Games',
          'icon': '',
          'is_dir': true,
        },
      ],
      'portal': null,
      'style': <String, dynamic>{
        'opacity': 0.55,
        'tint': <int>[10, 10, 14],
        'titlebar_tint': <int>[5, 5, 8],
        'icon_size': 40,
        'show_titles': true,
        'hide_scrollbars': true,
        'corner_radius': 10,
        'fade_until_mouseover': false,
        'rollup_enabled': true,
        'tabs_enabled': true,
        'tabs_mouseover': false,
        'lock_all': false,
        'snap_enabled': true,
      },
      'visible': true,
      'peek': false,
    };

    await tester.pumpWidget(PicketRoot(mode: 'picket', host: host));
    await tester.pump();

    expect(find.text('Programs'), findsWidgets);
    // Item labels are painted on the single items surface, not
    // Text widgets (one layer scrolls; ~100 cell layers stepped).
    expect(find.byType(CustomPaint), findsWidgets);
    expect(find.byIcon(Icons.menu), findsOneWidget);

    // Hamburger opens the picket menu.
    await tester.tap(find.byIcon(Icons.menu));
    await tester.pumpAndSettle();
    expect(find.text('Rename'), findsOneWidget);
    expect(find.text('Configure'), findsOneWidget);
  });

  testWidgets('settings renders sidebar and About tab',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1000, 1400);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);

    final host = Host();
    host.state.value = <String, dynamic>{
      'type': 'state',
      'config': <String, dynamic>{
        'fences': <dynamic>[],
        'rules': <dynamic>[
          <String, dynamic>{
            'kind': 'Folders',
            'fence_title': 'Folders',
            'enabled': true,
          },
        ],
        'opacity': 0.55,
        'tint': <int>[10, 10, 14],
        'titlebar_tint': <int>[5, 5, 8],
        'icon_size': 40,
        'corner_radius': 10,
        'light_theme': false,
        'hidden': false,
        'page': 0,
      },
      'status': '',
      'version': '1.0.0',
      'firstLaunch': false,
      'hasBackup': false,
      'backups': <dynamic>[],
      'update': null,
      'configDir': r'C:\Users\test\AppData\Roaming\Picket',
    };

    await tester.pumpWidget(PicketRoot(mode: 'settings', host: host));
    await tester.pump();

    expect(find.text('Welcome'), findsWidgets);
    expect(find.text('Personalization'), findsOneWidget);
    expect(find.text('Getting started'), findsOneWidget);

    await tester.tap(find.text('About'));
    await tester.pump();
    expect(find.text('Version 1.0.0'), findsOneWidget);
    expect(find.text('Venmo @Shawn-Rodis'), findsOneWidget);
    expect(find.text(r'Cash App $ShawnRodis'), findsOneWidget);
    await tester.pump(const Duration(milliseconds: 600));
  });

  testWidgets('titlebar tap pins picket open', (WidgetTester tester) async {
    tester.view.physicalSize = const Size(420, 320);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final host = Host();
    host.state.value = <String, dynamic>{
      'type': 'state',
      'fence': <String, dynamic>{
        'id': 1, 'title': 'Programs', 'x': 0, 'y': 0, 'w': 420, 'h': 320,
        'rolled_up': true, 'active_tab': 0, 'sort': 'Name',
        'list_view': false, 'icon_size': null, 'opacity': null,
        'tint': null, 'locked': false,
        'tabs': <dynamic>[<String, dynamic>{'title': 'Programs'}],
      },
      'items': <dynamic>[],
      'portal': null,
      'style': <String, dynamic>{
        'opacity': 0.55, 'tint': <int>[10, 10, 14],
        'titlebar_tint': <int>[5, 5, 8], 'icon_size': 40,
        'show_titles': true, 'hide_scrollbars': true,
        'corner_radius': 10, 'fade_until_mouseover': false,
        'rollup_enabled': true, 'tabs_enabled': true,
        'tabs_mouseover': false, 'lock_all': false, 'snap_enabled': true,
      },
      'visible': true, 'peek': false,
    };
    await tester.pumpWidget(PicketRoot(mode: 'picket', host: host));
    await tester.pump();
    await tester.tapAt(const Offset(210, 17));
    await tester.pump();
    expect(
      host.sentWithoutSocket
          .any((Json e) => e['type'] == 'toggleRollup'),
      isTrue,
    );
  });

  testWidgets('recycle bin loose icon opens on double tap',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(84, 104);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final host = Host();
    host.state.value = <String, dynamic>{
      'type': 'state', 'icon': '', 'x': 14, 'y': 14, 'visible': true,
    };
    await tester.pumpWidget(PicketRoot(mode: 'recycle', host: host));
    await tester.pump();
    expect(find.text('Recycle Bin'), findsOneWidget);
    await tester.tapAt(const Offset(42, 52));
    await tester.pump(const Duration(milliseconds: 100));
    await tester.tapAt(const Offset(42, 52));
    await tester.pump();
    expect(
      host.sentWithoutSocket.any((Json e) => e['type'] == 'openRecycle'),
      isTrue,
    );
    // Flush the diagnostics log timer.
    await tester.pump(const Duration(milliseconds: 600));
  });

  test('bin clamps inside work area at 200% and every edge', () {
    // Server work area: 2560x1392 (taskbar below), bin 168x208.
    const areas = <Rect>[Rect.fromLTWH(0, 0, 2560, 1392)];
    final size = binWindowSize(2);
    // Old bottom anchor (work-bottom minus 120) pulled up.
    expect(clampBinOffset(const Offset(14, 1392 - 120), size, areas),
        const Offset(14, 1392 - 208));
    expect(clampBinOffset(const Offset(2500, 100), size, areas),
        const Offset(2560 - 168, 100));
    expect(clampBinOffset(const Offset(-50, -20), size, areas),
        Offset.zero);
    expect(clampBinOffset(const Offset(100, 1300), size, areas),
        const Offset(100, 1392 - 208));
    // Already inside: untouched.
    expect(clampBinOffset(const Offset(100, 100), size, areas),
        const Offset(100, 100));
    // No work areas known: pass through.
    expect(clampBinOffset(const Offset(14, 1272), size, const <Rect>[]),
        const Offset(14, 1272));
    // Nearest monitor by centre wins.
    const two = <Rect>[
      Rect.fromLTWH(0, 0, 2560, 1392),
      Rect.fromLTWH(2560, 0, 1440, 2512),
    ];
    expect(clampBinOffset(const Offset(3900, 2400), size, two),
        const Offset(4000 - 168, 2512 - 208));
  });

  test('bin snaps to bottom-left grid at any DPI', () {
    const areas = <Rect>[Rect.fromLTWH(0, 0, 2560, 1392)];
    for (final dpr in <double>[1, 1.5, 1.75, 2]) {
      final size = binWindowSize(dpr);
      // Default bottom-left is exactly on-grid.
      final def = Offset(14, 1392 - 16 - size.height);
      expect(snapBinOffset(def, size, areas, dpr), def);
      final step = kBinGridLogical * dpr;
      expect(
          snapBinOffset(def + Offset(step * 0.4, -step * 0.4),
              size, areas, dpr),
          def);
      expect(
          snapBinOffset(def + Offset(step * 1.4, -step * 1.4),
              size, areas, dpr),
          def + Offset(step, -step));
    }
    // Edges at 200%: last grid line that fits, never past.
    final size = binWindowSize(2);
    expect(snapBinOffset(const Offset(2500, 100), size, areas, 2),
        const Offset(2382, 112));
    expect(snapBinOffset(const Offset(-50, -20), size, areas, 2),
        const Offset(14, 16));
    expect(snapBinOffset(const Offset(100, 1300), size, areas, 2),
        const Offset(110, 1168));
    // Already on-grid: untouched.
    expect(snapBinOffset(const Offset(110, 112), size, areas, 2),
        const Offset(110, 112));
    // Nearest monitor's grid wins.
    const two = <Rect>[
      Rect.fromLTWH(0, 0, 2560, 1392),
      Rect.fromLTWH(2560, 0, 1440, 2512),
    ];
    expect(snapBinOffset(const Offset(3900, 2400), size, two, 2),
        const Offset(2560 + 14 + 39 * 32, 2512 - 16 - 208));
    expect(snapBinOffset(const Offset(33, 44), size, const <Rect>[], 2),
        const Offset(33, 44));
  });

  test('bin window scales with host DPI, badge label caps', () {
    expect(binWindowSize(1), const Size(84, 104));
    expect(binWindowSize(2), const Size(168, 208));
    expect(binWindowSize(1.75), const Size(147, 182));
    expect(binBadgeLabel(1), '1');
    expect(binBadgeLabel(99), '99');
    expect(binBadgeLabel(100), '99+');
  });

  testWidgets('bin badge fully inside window at every DPI/count',
      (WidgetTester tester) async {
    addTearDown(tester.view.reset);
    for (final dpr in <double>[1, 1.5, 1.75, 2]) {
      for (final count in <int>[1, 9, 10, 99, 150]) {
        final size = binWindowSize(dpr);
        tester.view.physicalSize = size;
        tester.view.devicePixelRatio = dpr;
        final host = Host();
        host.state.value = <String, dynamic>{
          'type': 'state', 'icon': '', 'count': count,
          'x': 14, 'y': 14, 'visible': true, 'dpiScale': dpr,
        };
        await tester.pumpWidget(PicketRoot(mode: 'recycle', host: host));
        await tester.pump();
        final badge = find.byKey(const ValueKey<String>('bin-badge'));
        expect(badge, findsOneWidget, reason: 'dpr=$dpr count=$count');
        final rect = tester.getRect(badge);
        // Logical viewport is the 84x104 design size at any DPI.
        expect(rect.left, greaterThanOrEqualTo(0),
            reason: 'dpr=$dpr count=$count rect=$rect');
        expect(rect.top, greaterThanOrEqualTo(0),
            reason: 'dpr=$dpr count=$count rect=$rect');
        expect(rect.right, lessThanOrEqualTo(84),
            reason: 'dpr=$dpr count=$count rect=$rect');
        expect(rect.bottom, lessThanOrEqualTo(104),
            reason: 'dpr=$dpr count=$count rect=$rect');
        expect(find.text(binBadgeLabel(count)), findsOneWidget);
      }
    }
    await tester.pump(const Duration(milliseconds: 600));
  });

  testWidgets('changelog toast shows once and dismisses',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(400, 170);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final host = Host();
    host.state.value = <String, dynamic>{
      'type': 'state',
      'toast': <String, dynamic>{
        'tag': 'v1.2.0',
        'text': 'Automatic updates are here.',
      },
      'x': 100, 'y': 100, 'w': 400, 'h': 170, 'dpiScale': 1,
    };
    await tester.pumpWidget(PicketRoot(mode: 'toast', host: host));
    await tester.pump();
    expect(find.text('Picket updated to v1.2.0'), findsOneWidget);
    expect(find.text('Automatic updates are here.'), findsOneWidget);
    await tester.tap(find.byIcon(Icons.close));
    await tester.pump();
    expect(
      host.sentWithoutSocket
          .any((Json e) => e['type'] == 'dismissToast'),
      isTrue,
    );
  });

  test('only hidden/paused/detached suspend idle work', () {
    // Inactive = unfocused but still on the desktop: a picket
    // must keep rendering/polling then, or gauges freeze
    // whenever another window takes focus.
    expect(lifecycleHidden(ui.AppLifecycleState.resumed), isFalse);
    expect(lifecycleHidden(ui.AppLifecycleState.inactive), isFalse);
    expect(lifecycleHidden(ui.AppLifecycleState.hidden), isTrue);
    expect(lifecycleHidden(ui.AppLifecycleState.paused), isTrue);
    expect(lifecycleHidden(ui.AppLifecycleState.detached), isTrue);
  });

  testWidgets('widget picket reports visibility on expand/roll',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(440, 560);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final host = Host();
    Map<String, dynamic> state(bool rolled) => <String, dynamic>{
          'type': 'state',
          'fence': <String, dynamic>{
            'id': 7, 'title': 'Homestead', 'x': 0, 'y': 0,
            'w': 440, 'h': 560, 'rolled_up': rolled,
            'widget': true, 'keep_open': false,
            'active_tab': 0, 'sort': 'Name', 'list_view': false,
            'icon_size': null, 'opacity': null, 'tint': null,
            'locked': false,
            'tabs': <dynamic>[
              <String, dynamic>{'title': 'Homestead'},
            ],
          },
          'items': <dynamic>[],
          'portal': null,
          'style': <String, dynamic>{
            'opacity': 1.0, 'tint': <int>[0, 0, 0],
            'titlebar_tint': <int>[0, 0, 0], 'icon_size': 56,
            'show_titles': true, 'hide_scrollbars': true,
            'corner_radius': 10, 'fade_until_mouseover': false,
            'rollup_enabled': true, 'tabs_enabled': true,
            'tabs_mouseover': false, 'lock_all': false,
            'snap_enabled': true, 'titlebar_height': 72,
          },
          'visible': true, 'peek': false, 'homestead': null,
        };
    host.state.value = state(true);
    await tester.pumpWidget(PicketRoot(mode: 'picket', host: host));
    await tester.pump();
    await tester.pump();
    bool reported(bool v) => host.sentWithoutSocket.any(
        (Json e) => e['type'] == 'widgetVisibility' && e['visible'] == v);
    expect(reported(false), isTrue, reason: 'rolled reports hidden');
    expect(reported(true), isFalse);
    host.state.value = state(false);
    await tester.pump();
    await tester.pump();
    expect(reported(true), isTrue, reason: 'expand reports visible');
    // Unmount now so dispose's diag-log write happens here,
    // then drain its 500ms batch timer before teardown.
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(milliseconds: 600));
  });
}

void sendLogTests() {
  test('send log url keeps newest lines within budget', () {
    final log = List.generate(
        500, (i) => '2026-12-27 event number $i with some detail text')
        .join('\n');
    final url = sendLogIssueUrl(log, '1.3.0');
    expect(url.length, lessThanOrEqualTo(6000));
    expect(url,
        startsWith('https://github.com/shawnrodis/Picket/issues/new?title='));
    expect(url, contains('event%20number%20499'));
    expect(url, isNot(contains('event%20number%200%20')));
    expect(url, contains('newest%20lines%20only'));
  });

  test('health line leads copy and send log; stall dedupes', () {
    const health = 'health: app=Picket version=1.3.0 build=abc '
        'os=windows uptime=5m update=up to date';
    final copied = diagnosticsCopyText('one\ntwo',
        now: DateTime(2026, 12, 30), healthLine: health);
    expect(copied.split('\n').first, health);
    final big = diagnosticsCopyText('x' * 100000,
        now: DateTime(2026, 12, 30), healthLine: health);
    expect(big.split('\n').first, health);
    expect(big.length, lessThan(24500));
    final url = sendLogIssueUrl('a log line', '1.3.0',
        healthLine: health);
    expect(Uri.decodeComponent(url),
        contains('```\nhealth: app=Picket'));
    final w = UiStallWatchdog();
    final t0 = DateTime(2026, 12, 30, 12);
    expect(w.allow(const Duration(seconds: 2), t0), isFalse);
    expect(w.allow(const Duration(milliseconds: 2500), t0), isTrue);
    expect(
        w.allow(const Duration(seconds: 5),
            t0.add(const Duration(seconds: 10))),
        isFalse);
    expect(
        w.allow(const Duration(seconds: 5),
            t0.add(const Duration(seconds: 61))),
        isTrue);
  });

  test('send log url redacts again and handles empty', () {
    final url = sendLogIssueUrl(
        r'login token=abc123 from 192.168.1.50 at C:\Users\someone\file',
        '1.3.0');
    expect(url, isNot(contains('abc123')));
    expect(url, isNot(contains('192.168')));
    expect(url, isNot(contains('someone')));
    expect(sendLogIssueUrl('', '1.3.0'), contains('log%20is%20empty'));
    final big = List.generate(
        5000, (i) => 'line $i some diagnostics text here').join('\n');
    final copied = diagnosticsCopyText(big,
        now: DateTime(2026, 12, 28, 11, 0));
    expect(copied, startsWith('Picket diagnostics (copied '));
    expect(copied, contains('newest '));
    expect(copied, contains('line 4999'));
    expect(copied, isNot(contains('line 0 ')));
    expect(copied.length, lessThan(24500));
    expect(diagnosticsCopyText(''), '');
  });

  testWidgets('updater buttons lock while busy and on press',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1000, 900);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    Map<String, dynamic> state(bool busy) => <String, dynamic>{
          'type': 'state',
          'config': <String, dynamic>{
            'fences': <dynamic>[], 'rules': <dynamic>[],
            'opacity': 0.55, 'tint': <int>[10, 10, 14],
            'titlebar_tint': <int>[5, 5, 8], 'icon_size': 40,
            'corner_radius': 10, 'light_theme': false,
            'hidden': false, 'page': 0,
          },
          'status': busy ? 'Checking...' : '',
          'version': '1.3.0', 'firstLaunch': false,
          'hasBackup': false, 'backups': <dynamic>[],
          'update': null, 'updateBusy': busy,
          'updateNowBusy': busy,
          'updateProgress': busy ? 'Checking for updates...' : '',
          'updateTerminal': busy ? '' : 'up to date',
          'configDir': r'C:\Users\test\AppData\Roaming\Picket',
        };
    final host = Host();
    host.state.value = state(true);
    await tester.pumpWidget(PicketRoot(mode: 'settings', host: host));
    await tester.pump();
    await tester.tap(find.text('About'));
    await tester.pump();
    // Host-busy: both updater buttons disabled, progress shown.
    for (final label in ['Check for updates', 'Reinstall / patch']) {
      final button = tester.widget<OutlinedButton>(find.ancestor(
          of: find.text(label), matching: find.byType(OutlinedButton)));
      expect(button.onPressed, isNull, reason: label);
    }
    expect(find.text('Checking for updates...'), findsOneWidget);
    expect(find.byType(CircularProgressIndicator), findsWidgets);

    // Unlocked with a terminal reason, then a press locks in
    // the same frame and a double-click sends only once.
    host.state.value = state(false);
    await tester.pump();
    expect(find.text('Updater: up to date'), findsOneWidget);
    await tester.tap(find.text('Check for updates'));
    await tester.pump();
    await tester.tap(find.text('Working…').first,
        warnIfMissed: false);
    await tester.pump();
    final sent = host.sentWithoutSocket
        .where((Json e) =>
            e['type'] == 'action' && e['name'] == 'checkUpdate')
        .length;
    expect(sent, 1);
    final reinstall = tester.widget<OutlinedButton>(find.ancestor(
        of: find.text('Reinstall / patch'),
        matching: find.byType(OutlinedButton)));
    expect(reinstall.onPressed, isNull);
    // Flush the diagnostics batch timer.
    await tester.pump(const Duration(milliseconds: 600));
  });

  test('nav/action logging throttle and mismatch warning', () {
    expect(
        shouldLogNavAction(
            lastKey: 'nav:About', lastMs: 1000, key: 'nav:About', nowMs: 1500),
        isFalse);
    expect(
        shouldLogNavAction(
            lastKey: 'nav:About', lastMs: 1000, key: 'nav:About', nowMs: 2000),
        isTrue);
    expect(
        shouldLogNavAction(
            lastKey: 'nav:About', lastMs: 1000, key: 'nav:Layout', nowMs: 1001),
        isTrue);
    expect(
        navMismatchWarning(
            selectedIndex: 1,
            tabTitles: const ['Welcome', 'About'],
            contentTitles: const ['Welcome', 'About']),
        isNull);
    expect(
        navMismatchWarning(
            selectedIndex: 1,
            tabTitles: const ['Welcome', 'About'],
            contentTitles: const ['Welcome']),
        contains('no content page'));
    expect(
        navMismatchWarning(
            selectedIndex: 5,
            tabTitles: const ['Welcome'],
            contentTitles: const ['Welcome']),
        contains('outside'));
  });
}
