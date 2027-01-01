// Picket v1.3.0 — Flutter UI for picket windows and the settings window.
// The Rust host owns all state; this process is a thin view. It connects to
// the host over loopback TCP (newline-delimited JSON) and talks to the
// native Windows runner over the 'picket/window' method channel for window
// dragging, resizing, geometry, peek/lock, and file drops.
import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math' as math;
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/services.dart';

typedef Json = Map<String, dynamic>;

const Color kAccent = Color.fromRGBO(124, 92, 255, 1);
const MethodChannel kWindowChannel = MethodChannel('picket/window');
const double kTitlebarHeight = 34; // default logical px; global setting overrides

/// Idle-work counters (v1.3.0), logged on transitions only
/// (camera pause/resume, visibility reports) so idle claims
/// carry numbers. Static: one window process, one set.
class IdleCounters {
  static int cameraFetches = 0;
  static int cameraFrames = 0;
  static int cameraUnchanged = 0;
  static int cameraPauses = 0;
  static int iconDecodes = 0;
  static int iconReused = 0;
  static int visibilityReports = 0;
  static String get line =>
      'counters camera_fetches=$cameraFetches '
      'camera_frames=$cameraFrames '
      'camera_unchanged=$cameraUnchanged '
      'camera_pauses=$cameraPauses icon_decodes=$iconDecodes '
      'icon_reused=$iconReused '
      'visibility_reports=$visibilityReports';
}

/// True only when the window is not on screen (minimized /
/// hidden). `inactive` on Windows desktop just means another
/// window has focus — the picket is still visible on the
/// desktop, so it must keep rendering and polling.
bool lifecycleHidden(AppLifecycleState state) =>
    state == AppLifecycleState.hidden ||
    state == AppLifecycleState.paused ||
    state == AppLifecycleState.detached;

// ---------------------------------------------------------------------------
// Homestead widget staleness (patched 2026-12-25): system time is the
// reference. A snapshot/frame older than its threshold is labeled stale
// instead of pretending to be live — the pre-hibernate widget that sat
// showing last night's camera frame is what this exists for.
// ---------------------------------------------------------------------------

/// Snapshot data older than this is stale (feed polls every 2 s).
const Duration kFeedStaleAfter = Duration(seconds: 30);

/// No new camera frame for this long while visible is stale
/// (frames arrive at 12 fps / native when the pump runs).
const Duration kFrameStaleAfter = Duration(seconds: 10);

bool isStaleAt(DateTime? stamp, DateTime now, Duration after) =>
    stamp != null && now.difference(stamp) > after;

/// Car data older than 30 min renders stale (2027-01-01:
/// hour-old driving data read as current after parking).
/// Unknown report time is stale. Mirrors Homestead drone.rs.
const Duration kCarStaleAfter = Duration(minutes: 30);

bool carDataStale(int? updatedMs, DateTime now) => updatedMs == null ||
    now.millisecondsSinceEpoch - updatedMs > kCarStaleAfter.inMilliseconds;

String carAgeLabel(int updatedMs, DateTime now) {
  final secs = ((now.millisecondsSinceEpoch - updatedMs) / 1000)
      .floor().clamp(0, 1 << 62);
  if (secs < 60) return 'just now';
  if (secs < 3600) return '${secs ~/ 60} min ago';
  if (secs < 86400) return '${secs ~/ 3600} hr ago';
  return '${secs ~/ 86400} days ago';
}

/// Names both clocks: car report time vs DroneMobile check.
String carDataLabel(int? updatedMs, int? fetchedMs, DateTime now) {
  String clock(int ms) =>
      clockLabel(DateTime.fromMillisecondsSinceEpoch(ms));
  if (updatedMs == null) {
    return fetchedMs == null
        ? '⚠ Stale — car report time unknown'
        : '⚠ Stale — car report time unknown · checked DroneMobile ${clock(fetchedMs)}';
  }
  final checked = (fetchedMs != null && fetchedMs - updatedMs > 15 * 60000)
      ? ' · checked DroneMobile ${clock(fetchedMs)}' : '';
  if (carDataStale(updatedMs, now)) {
    return '⚠ Stale — car last reported ${clock(updatedMs)} '
        '(${carAgeLabel(updatedMs, now)})$checked';
  }
  return 'Car reported ${carAgeLabel(updatedMs, now)} · ${clock(updatedMs)}$checked';
}

String carAsOfPrefix(int? updatedMs, DateTime now) =>
    !carDataStale(updatedMs, now) ? ''
        : updatedMs == null ? 'Last known: '
        : 'As of ${clockLabel(DateTime.fromMillisecondsSinceEpoch(updatedMs))}: ';

/// "8:00 PM" / "8:00:05 PM" wall-clock label for a stale badge.
String clockLabel(DateTime t, {bool seconds = false}) {
  final h12 = t.hour % 12 == 0 ? 12 : t.hour % 12;
  final mm = t.minute.toString().padLeft(2, '0');
  final ss = seconds ? ':${t.second.toString().padLeft(2, '0')}' : '';
  return '$h12:$mm$ss ${t.hour < 12 ? 'AM' : 'PM'}';
}

// ---------------------------------------------------------------------------
// JSON helpers (host state is untyped; never trust a field's presence/type)
// ---------------------------------------------------------------------------

Json asJson(Object? v) {
  if (v is Map) {
    return v.map((k, value) => MapEntry(k.toString(), value));
  }
  return <String, dynamic>{};
}

List<dynamic> asList(Object? v) => v is List ? v : const <dynamic>[];

double asDouble(Object? v, double fallback) =>
    v is num ? v.toDouble() : fallback;

int asInt(Object? v, int fallback) => v is num ? v.toInt() : fallback;

bool asBool(Object? v, bool fallback) => v is bool ? v : fallback;

String asString(Object? v, [String fallback = '']) =>
    v is String ? v : fallback;

/// [r, g, b] (0-255) from host state, or [fallback] when absent/malformed.
List<int> asRgb(Object? v, List<int> fallback) {
  if (v is List && v.length >= 3 && v[0] is num && v[1] is num && v[2] is num) {
    return <int>[
      (v[0] as num).toInt().clamp(0, 255).toInt(),
      (v[1] as num).toInt().clamp(0, 255).toInt(),
      (v[2] as num).toInt().clamp(0, 255).toInt(),
    ];
  }
  return fallback;
}

Color rgbColor(List<int> rgb, [double alpha = 1]) =>
    Color.fromRGBO(rgb[0], rgb[1], rgb[2], alpha.clamp(0.0, 1.0).toDouble());

bool rgbEquals(List<int> a, List<int> b) =>
    a.length == b.length && a[0] == b[0] && a[1] == b[1] && a[2] == b[2];

// ---------------------------------------------------------------------------
// Host connection
// ---------------------------------------------------------------------------

class Host {
  Host();

  Socket? _socket;
  final ValueNotifier<Json?> state = ValueNotifier<Json?>(null);

  /// Events sent while there is no socket (widget tests, --port omitted).
  final List<Json> sentWithoutSocket = <Json>[];

  void send(Json event) {
    final socket = _socket;
    if (socket == null) {
      sentWithoutSocket.add(event);
      return;
    }
    try {
      socket.write('${jsonEncode(event)}\n');
    } catch (_) {
      // Socket is going away; the listen callbacks exit the process.
    }
  }

  Future<void> flush() async {
    try {
      await _socket?.flush();
    } catch (_) {}
  }

  Future<void> connect(int port, String mode, int id) async {
    try {
      final socket = await Socket.connect(InternetAddress.loopbackIPv4, port);
      _socket = socket;
      socket.write('${jsonEncode(<String, dynamic>{
            'hello': mode,
            'id': id,
          })}\n');
      final buffer = StringBuffer();
      socket.listen(
        (List<int> data) {
          buffer.write(utf8.decode(data, allowMalformed: true));
          var text = buffer.toString();
          var newline = text.indexOf('\n');
          while (newline >= 0) {
            final line = text.substring(0, newline).trim();
            text = text.substring(newline + 1);
            if (line.isNotEmpty) {
              try {
                final decoded = jsonDecode(line);
                if (decoded is Map) {
                  state.value = asJson(decoded);
                }
              } catch (_) {
                // Malformed state line: log throttled, the next
                // state supersedes it.
                final now = DateTime.now().millisecondsSinceEpoch;
                if (now - _lastMalformedLogMs > 60000) {
                  _lastMalformedLogMs = now;
                  diagLogSync('host state malformed line ignored '
                      'bytes=${line.length}');
                }
              }
            }
            newline = text.indexOf('\n');
          }
          buffer
            ..clear()
            ..write(text);
        },
        onDone: () {
          diagLogSync('host connection closed mode=$mode id=$id; exiting');
          exit(0);
        },
        onError: (Object e) {
          diagLogSync('host connection error mode=$mode id=$id: $e; exiting');
          exit(0);
        },
        cancelOnError: true,
      );
    } catch (e) {
      // Host is not there (or went away before we connected):
      // nothing to show, but leave evidence.
      diagLogSync('host connect FAILED mode=$mode id=$id: $e; exiting');
      exit(0);
    }
  }
}

/// Fire-and-forget native window call; a missing runner (tests, other
/// platforms) must never take the UI down.
void nativeCall(String method, [Map<String, dynamic>? arguments]) {
  unawaited(() async {
    try {
      await kWindowChannel.invokeMethod<void>(method, arguments);
    } catch (_) {
      // MissingPluginException / PlatformException: ignore.
    }
  }());
}

/// Native call that returns a map (the bin's drag-end rect);
/// null when there is no runner to answer.
Future<Map<dynamic, dynamic>?> nativeCallMap(String method,
    [Map<String, dynamic>? arguments]) async {
  try {
    return await kWindowChannel
        .invokeMapMethod<dynamic, dynamic>(method, arguments);
  } catch (_) {
    return null;
  }
}

void main(List<String> args) {
  WidgetsFlutterBinding.ensureInitialized();
  var mode = 'picket';
  var port = 0;
  var id = 0;
  for (final arg in args) {
    if (arg.startsWith('--mode=')) {
      mode = arg.substring('--mode='.length);
    } else if (arg.startsWith('--port=')) {
      port = int.tryParse(arg.substring('--port='.length)) ?? 0;
    } else if (arg.startsWith('--id=')) {
      id = int.tryParse(arg.substring('--id='.length)) ?? 0;
    } else if (arg.startsWith('--downloads=')) {
      // Real Downloads from the host (known folder, may be D:).
      _downloadsDir = arg.substring('--downloads='.length);
    } else if (arg.startsWith('--version=')) {
      _appVersion = arg.substring('--version='.length);
    }
  }
  _windowMode = mode;
  _windowId = id;
  installCrashHandlers();
  SchedulerBinding.instance
      .addTimingsCallback(stallTimingsCallback);
  diagLog('${DateTime.now().toIso8601String()} startup: window '
      'mode=$mode id=$id version=$_appVersion '
      'os=${Platform.operatingSystem}');
  final host = Host();
  if (port > 0) {
    unawaited(host.connect(port, mode, id));
  }
  runZonedGuarded(
    () => runApp(PicketRoot(mode: mode, host: host)),
    (Object error, StackTrace stack) =>
        writeCrashReport('zone', error, stack),
  );
}

class PicketRoot extends StatelessWidget {
  const PicketRoot({super.key, required this.mode, required this.host});

  final String mode;
  final Host host;

  @override
  Widget build(BuildContext context) {
    return ValueListenableBuilder<Json?>(
      valueListenable: host.state,
      builder: (BuildContext context, Json? state, Widget? child) {
        final isSettings = mode == 'settings';
        final config = asJson(state?['config']);
        final light = isSettings && asBool(config['light_theme'], false);
        final base = light ? ThemeData.light() : ThemeData.dark();
        return MaterialApp(
          debugShowCheckedModeBanner: false,
          title: isSettings ? 'Picket Settings' : 'Picket',
          theme: base.copyWith(
            // Segoe UI + Flutter's AA text rendering; avoids jagged fallback font.
            textTheme: base.textTheme.apply(fontFamily: 'Segoe UI'),
            primaryTextTheme: base.primaryTextTheme.apply(fontFamily: 'Segoe UI'),
            colorScheme: base.colorScheme.copyWith(
              primary: kAccent,
              secondary: kAccent,
            ),
            scaffoldBackgroundColor:
                isSettings ? null : Colors.transparent,
            sliderTheme: base.sliderTheme.copyWith(
              activeTrackColor: kAccent,
              thumbColor: kAccent,
              overlayColor: kAccent.withValues(alpha: 0.16),
            ),
            checkboxTheme: base.checkboxTheme.copyWith(
              fillColor: WidgetStateProperty.resolveWith<Color?>(
                (Set<WidgetState> states) =>
                    states.contains(WidgetState.selected) ? kAccent : null,
              ),
            ),
          ),
          home: isSettings
              ? SettingsPage(host: host, state: state)
              : (mode == 'recycle'
                  ? RecyclePage(host: host, state: state)
                  : (mode == 'toast'
                      ? ToastPage(host: host, state: state)
                      : PicketPage(host: host, state: state))),
        );
      },
    );
  }
}

// ---------------------------------------------------------------------------
// Mini-picket preview graphic (settings header, mirrors the egui preview)
// ---------------------------------------------------------------------------

const List<Color> kPreviewIconColors = <Color>[
  Color.fromRGBO(96, 165, 250, 1),
  Color.fromRGBO(244, 114, 182, 1),
  Color.fromRGBO(52, 211, 153, 1),
  Color.fromRGBO(251, 191, 36, 1),
];

class PreviewPainter extends CustomPainter {
  const PreviewPainter(this.variant, {this.version = ''});
  final String version;

  /// Tab title; Rollup/Tabs/Pages/Hide/Peek get their own composition.
  final String variant;

  void _fence(Canvas canvas, Rect r, String title, bool rolled) {
    final rr = RRect.fromRectAndRadius(r, const Radius.circular(8));
    canvas.drawRRect(
      rr,
      Paint()..color = const Color.fromRGBO(10, 10, 16, 200 / 255),
    );
    canvas.drawRRect(
      rr.deflate(0.5),
      Paint()
        ..color = kAccent
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1,
    );
    final tp = TextPainter(
      text: TextSpan(
        text: title,
        style: const TextStyle(color: Colors.white, fontSize: 12),
      ),
      textDirection: TextDirection.ltr,
      maxLines: 1,
      ellipsis: '…',
    )..layout(maxWidth: r.width - 12);
    tp.paint(canvas, Offset(r.center.dx - tp.width / 2, r.top + 12 - tp.height / 2));
    // Titlebar strip.
    canvas.drawRRect(
      RRect.fromRectAndCorners(
        Rect.fromLTWH(r.left, r.top, r.width, 24),
        topLeft: const Radius.circular(8),
        topRight: const Radius.circular(8),
      ),
      Paint()..color = Colors.white.withValues(alpha: 0.06),
    );
    if (rolled) return;
    for (var i = 0; i < 8; i++) {
      final x = r.left + 18 + (i % 4) * 34.0;
      final y = r.top + 36 + (i ~/ 4) * 34.0;
      if (x + 20 > r.right - 6 || y + 20 > r.bottom - 6) continue;
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          Rect.fromLTWH(x, y, 20, 20),
          const Radius.circular(5),
        ),
        Paint()..color = kPreviewIconColors[i % 4],
      );
    }
  }

  void _label(Canvas canvas, Offset center, String text) {
    final tp = TextPainter(
      text: TextSpan(
        text: text,
        style: const TextStyle(color: Colors.white, fontSize: 15),
      ),
      textDirection: TextDirection.ltr,
    )..layout();
    tp.paint(canvas, center - Offset(tp.width / 2, tp.height / 2));
  }

  void _keycap(Canvas canvas, Rect r, String text) {
    canvas.drawRRect(
      RRect.fromRectAndRadius(r, const Radius.circular(6)),
      Paint()..color = const Color.fromRGBO(30, 30, 42, 1),
    );
    canvas.drawRRect(
      RRect.fromRectAndRadius(r, const Radius.circular(6)),
      Paint()
        ..color = Colors.white.withValues(alpha: 0.35)
        ..style = PaintingStyle.stroke,
    );
    _label(canvas, r.center, text);
  }

  void _arrow(Canvas canvas, Offset a, Offset b) {
    final paint = Paint()
      ..color = kAccent
      ..strokeWidth = 2.5
      ..strokeCap = StrokeCap.round;
    canvas.drawLine(a, b, paint);
    final dir = (b - a) / (b - a).distance;
    final perp = Offset(-dir.dy, dir.dx);
    canvas.drawLine(b, b - dir * 10 + perp * 5, paint);
    canvas.drawLine(b, b - dir * 10 - perp * 5, paint);
  }

  @override
  void paint(Canvas canvas, Size size) {
    // Designed on a 470x124 canvas. Scale uniformly (never stretch:
    // non-uniform sx/sy squashed icons and text) and centre, with
    // the backdrop filling the full box behind it.
    canvas.drawRect(
      Offset.zero & size,
      Paint()
        ..shader = ui.Gradient.linear(
          Offset.zero,
          Offset(size.width, size.height),
          const <Color>[
            Color.fromRGBO(16, 13, 30, 1),
            Color.fromRGBO(5, 5, 9, 1),
          ],
        ),
    );
    final scale = math.min(size.width / 470, size.height / 124);
    canvas.save();
    canvas.translate(
      (size.width - 470 * scale) / 2,
      (size.height - 124 * scale) / 2,
    );
    canvas.scale(scale);
    const rect = Rect.fromLTWH(0, 0, 470, 124);
    // Wallpaper glow (not on About: the circle sat right over the
    // icon and version label).
    if (variant != 'About') {
      canvas.drawCircle(
        Offset(rect.center.dx + 120, rect.center.dy),
        70,
        Paint()..color = kAccent.withValues(alpha: 40 / 255),
      );
    }
    switch (variant) {
      case 'Rollup':
        _fence(canvas, const Rect.fromLTWH(30, 14, 170, 26),
            'Files & Documents', true);
        _arrow(canvas, const Offset(115, 52), const Offset(115, 84));
        _fence(canvas, const Rect.fromLTWH(230, 14, 170, 96), 'Programs', false);
        _label(canvas, const Offset(115, 104), 'hover');
      case 'Tabs':
        _fence(canvas, const Rect.fromLTWH(50, 30, 240, 80),
            'General', false);
        // Tab strip above the picket.
        for (var i = 0; i < 3; i++) {
          final tab = Rect.fromLTWH(58 + i * 76.0, 12, 70, 20);
          canvas.drawRRect(
            RRect.fromRectAndCorners(tab,
                topLeft: const Radius.circular(6),
                topRight: const Radius.circular(6)),
            Paint()
              ..color = i == 0
                  ? kAccent.withValues(alpha: 0.55)
                  : const Color.fromRGBO(30, 30, 42, 1),
          );
        }
        _label(canvas, Offset(rect.center.dx + 130, rect.center.dy), 'Shift-click\nto detach');
      case 'Pages':
        const titles = <String>['Home', 'Work', 'Games'];
        for (var i = 0; i < 3; i++) {
          _fence(canvas, Rect.fromLTWH(30 + i * 150.0, 16, 130, 80),
              titles[i], false);
          canvas.drawCircle(
            Offset(235 + (i - 1) * 18.0, 112),
            i == 0 ? 4 : 3,
            Paint()
              ..color = i == 0
                  ? kAccent
                  : Colors.white.withValues(alpha: 0.35),
          );
        }
      case 'Peek':
        // Picket floating above stacked windows.
        for (var i = 0; i < 2; i++) {
          canvas.drawRRect(
            RRect.fromRectAndRadius(
              Rect.fromLTWH(40 + i * 22.0, 34 + i * 18.0, 190, 72),
              const Radius.circular(8),
            ),
            Paint()..color = const Color.fromRGBO(42, 42, 58, 1),
          );
        }
        _fence(canvas, const Rect.fromLTWH(60, 14, 190, 72), 'Programs', false);
        _keycap(canvas, const Rect.fromLTWH(300, 44, 58, 34), 'Win');
        _label(canvas, const Offset(368, 61), '+');
        _keycap(canvas, const Rect.fromLTWH(380, 44, 66, 34), 'Space');
      case 'Hide':
        // Faded pickets, double-click brings them back.
        canvas.saveLayer(
          rect,
          Paint()..color = Colors.white.withValues(alpha: 0.3),
        );
        _fence(canvas, const Rect.fromLTWH(40, 18, 190, 92), 'Programs', false);
        _fence(canvas, const Rect.fromLTWH(250, 18, 190, 26), 'Folders', true);
        canvas.restore();
        _label(canvas, const Offset(345, 78), 'double-click\ndesktop');
      case 'Folder Portals':
        _fence(canvas, const Rect.fromLTWH(30, 16, 220, 92), 'Documents', false);
        // Portal path bar under the title.
        canvas.drawRRect(
          RRect.fromRectAndRadius(
            const Rect.fromLTWH(280, 30, 160, 24),
            const Radius.circular(6),
          ),
          Paint()..color = const Color.fromRGBO(10, 10, 16, 200 / 255),
        );
        canvas.drawRRect(
          RRect.fromRectAndRadius(
            const Rect.fromLTWH(280, 30, 160, 24),
            const Radius.circular(6),
          ),
          Paint()
            ..color = kAccent
            ..style = PaintingStyle.stroke,
        );
        _label(canvas, const Offset(360, 42), r'C:\Users\…\Docs');
        _fence(canvas, const Rect.fromLTWH(280, 66, 160, 26), 'Downloads', true);
      case 'Rules':
        _fence(canvas, const Rect.fromLTWH(250, 16, 190, 92), 'Programs', false);
        for (var i = 0; i < 3; i++) {
          final y = 30.0 + i * 28;
          canvas.drawRRect(
            RRect.fromRectAndRadius(
              Rect.fromLTWH(36, y, 20, 20),
              const Radius.circular(5),
            ),
            Paint()..color = kPreviewIconColors[i % 4],
          );
          canvas.drawLine(
            Offset(64, y + 10),
            Offset(238, y + 10),
            Paint()
              ..color = kAccent.withValues(alpha: 0.7)
              ..strokeWidth = 2,
          );
          canvas.drawCircle(
            Offset(238, y + 10),
            3,
            Paint()..color = kAccent,
          );
        }
      case 'Personalization':
        _fence(canvas, const Rect.fromLTWH(30, 16, 200, 92), 'Programs', false);
        // Colour swatches + transparency slider.
        for (var i = 0; i < 4; i++) {
          canvas.drawCircle(
            Offset(282 + i * 42.0, 38),
            14,
            Paint()..color = kPreviewIconColors[i],
          );
        }
        canvas.drawRRect(
          RRect.fromRectAndRadius(
            const Rect.fromLTWH(268, 76, 172, 6),
            const Radius.circular(3),
          ),
          Paint()..color = Colors.white.withValues(alpha: 0.2),
        );
        canvas.drawRRect(
          RRect.fromRectAndRadius(
            const Rect.fromLTWH(268, 76, 100, 6),
            const Radius.circular(3),
          ),
          Paint()..color = kAccent,
        );
        canvas.drawCircle(const Offset(368, 79), 9,
            Paint()..color = Colors.white);
      case 'Layout':
        // Alignment guides between two pickets snapping flush.
        _fence(canvas, const Rect.fromLTWH(40, 16, 180, 92), 'Programs', false);
        _fence(canvas, const Rect.fromLTWH(240, 16, 180, 92), 'Folders', false);
        final guide = Paint()
          ..color = kAccent
          ..strokeWidth = 1.5;
        canvas.drawLine(const Offset(40, 8), const Offset(420, 8), guide);
        canvas.drawLine(const Offset(230, 8), const Offset(230, 116), guide);
        canvas.drawLine(const Offset(40, 116), const Offset(420, 116), guide);
      case 'About':
        // App icon mark: white pickets on charcoal, green ground.
        const logo = Rect.fromLTWH(185, 12, 100, 100);
        canvas.drawRRect(
          RRect.fromRectAndRadius(logo, const Radius.circular(20)),
          Paint()..color = const Color.fromRGBO(35, 38, 36, 1),
        );
        for (var i = 0; i < 3; i++) {
          final x = 208.0 + i * 24.0;
          final picket = Path()
            ..moveTo(x, 38)
            ..lineTo(x + 7, 28)
            ..lineTo(x + 14, 38)
            ..lineTo(x + 14, 92)
            ..lineTo(x, 92)
            ..close();
          canvas.drawPath(picket, Paint()..color = Colors.white);
        }
        canvas.drawRect(
          const Rect.fromLTWH(200, 52, 70, 6),
          Paint()..color = Colors.white.withValues(alpha: 0.85),
        );
        canvas.drawOval(
          const Rect.fromLTWH(198, 84, 74, 14),
          Paint()..color = const Color.fromRGBO(110, 220, 40, 1),
        );
        _label(canvas, const Offset(110, 62), 'Picket');
        _label(canvas, const Offset(365, 62),
            version.isEmpty ? 'v1.3.0' : 'v$version');
      default: // Welcome: desktop with pickets + draw-to-create.
        _fence(canvas, const Rect.fromLTWH(24, 16, 180, 92), 'Programs', false);
        _fence(canvas, const Rect.fromLTWH(224, 16, 180, 26), 'Folders', true);
        _fence(canvas, const Rect.fromLTWH(224, 56, 180, 26),
            'Files & Documents', true);
        // Dashed draw rectangle.
        final dash = Paint()
          ..color = kAccent
          ..strokeWidth = 1.5
          ..style = PaintingStyle.stroke;
        const draw = Rect.fromLTWH(340, 92, 104, 24);
        for (var x = draw.left; x < draw.right; x += 10) {
          canvas.drawLine(Offset(x, draw.top), Offset(x + 6, draw.top), dash);
          canvas.drawLine(
              Offset(x, draw.bottom), Offset(x + 6, draw.bottom), dash);
        }
    }
    canvas.restore();
  }

  @override
  bool shouldRepaint(PreviewPainter oldDelegate) =>
      oldDelegate.variant != variant ||
      oldDelegate.version != version;
}

/// App icon (assets/icon5.png), shown in the settings sidebar and About.
class PicketIcon extends StatelessWidget {
  const PicketIcon({super.key, required this.size});

  final double size;

  @override
  Widget build(BuildContext context) {
    // Backgroundless artwork only, no tile or rounded clip.
    // Decode at shown size x DPR (72 logical at 200% = 144px),
    // not the full 256px asset: crisp, a quarter the memory.
    final decode =
        (size * MediaQuery.devicePixelRatioOf(context)).round();
    return Image.asset(
      'assets/icon5.png',
      width: size,
      height: size,
      cacheWidth: decode,
      cacheHeight: decode,
      fit: BoxFit.contain,
    );
  }
}

// ---------------------------------------------------------------------------
// Picket window
// ---------------------------------------------------------------------------

/// Critically-damped spring for wheel scrolling. The old exponential
/// chase jumped to full velocity on every wheel tick (velocity
/// discontinuity = visible stutter, worst on high-res wheels sending
/// many small deltas). A spring keeps velocity continuous across
/// ticks: it eases in, peaks, and settles with no overshoot — the
/// same trick egui's smoothed delta + chase produced, but in one
/// integrator. Exact integration, so 60/165/240 Hz land identically.
class WheelChase {
  WheelChase(this.target, {this.omega = 38});

  double target;
  double velocity = 0;
  bool settled = false;

  /// Natural frequency (rad/s). Type-ahead jumps use 38 with
  /// feed-forward and glide full-framerate. Wheel uses 30 with
  /// NO feed-forward (see retarget).
  double omega;

  /// Move the target by [delta], feeding part of the step into
  /// velocity immediately. egui's exponential chase starts at full
  /// velocity (delta/tau); a pure spring starts at zero and feels
  /// like it is wading. Half the step as feed-forward keeps the
  /// instant response without the per-tick kick discontinuity.
  void retarget(double delta, double maxOffset,
      {bool feedForward = true}) {
    final old = target;
    target = (target + delta).clamp(0.0, maxOffset).toDouble();
    if (feedForward) {
      velocity = (velocity + (target - old) * omega * 0.5)
          .clamp(-4500.0, 4500.0)
          .toDouble();
    }
    // Wheel ticks must NOT feed forward: type-ahead is one big
    // retarget (one kick, smooth decay = butter), but the wheel
    // is a stream of small retargets, and kicking velocity on
    // every tick makes a sawtooth of lunges. Pure spring keeps
    // velocity continuous across ticks; consecutive notches
    // overlap into one glide.
    settled = false;
  }

  /// Advance [current] by [dt] seconds; returns the new offset.
  /// Sets [settled] when close enough to snap exactly to target.
  double step(double current, double dt) {
    final d = current - target;
    if (d.abs() < 0.25 && velocity.abs() < 10) {
      velocity = 0;
      settled = true;
      return target;
    }
    final decay = math.exp(-omega * dt);
    final coeff = velocity + omega * d;
    final next = target + (d + coeff * dt) * decay;
    velocity = (velocity - omega * coeff * dt) * decay;
    return next;
  }
}


// ---------------------------------------------------------------------------
// Items surface: one CustomPaint, no widget per icon.
//
// The grid used to be a GridView of ~100 cells, each with its own
// RepaintBoundary layer, GestureDetector and Draggable. At 165 Hz
// the frame budget is 6 ms; compositing 70+ visible layers (image +
// text each, batching broken at every layer boundary) plus sliver
// layout over a 100000px cacheExtent blew it, so scrolling stepped
// while the native clip-reveal opening animation glided. egui was
// butter because it drew every icon+label into one surface per
// frame. This does the same: one painter, precached ui.Images,
// cached label paragraphs, manual hit-testing. A scroll frame is
// now: spring step -> offset notifier -> repaint one layer.
// ---------------------------------------------------------------------------

int picketCols(double width, double cellWidth) =>
    math.max(1, ((width - 12 + 2) / (cellWidth + 2)).floor());

double picketCellW(double width, double cellWidth) {
  final cols = picketCols(width, cellWidth);
  return (width - 12 - (cols - 1) * 2) / cols;
}

class _ItemsPainter extends CustomPainter {
  _ItemsPainter({
    required Listenable repaint,
    required this.items,
    required this.offset,
    required this.selected,
    required this.hoverIndex,
    required this.dragPos,
    required this.dragItem,
    required this.images,
    required this.labels,
    required this.iconSize,
    required this.cellWidth,
    required this.cellHeight,
    required this.rowHeight,
    required this.showTitles,
    required this.listView,
    required this.showScrollbar,
    required this.maxOffset,
  }) : super(repaint: repaint);

  final List<Json> items;
  final ValueNotifier<double> offset;
  final ValueNotifier<String?> selected;
  final ValueNotifier<int> hoverIndex;
  final ValueNotifier<Offset?> dragPos;
  final Json? Function() dragItem;
  final Map<String, ui.Image> images;
  final Map<String, TextPainter> labels;
  final double iconSize;
  final double cellWidth;
  final double cellHeight;
  final double rowHeight;
  final bool showTitles;
  final bool listView;
  final bool showScrollbar;
  final double maxOffset;

  TextPainter _label(String name, double width, double fontSize,
      int maxLines) {
    final key = '$name|${width.round()}|$fontSize|$maxLines';
    return labels.putIfAbsent(key, () {
      if (labels.length > 2000) labels.clear();
      return TextPainter(
        text: TextSpan(
          text: name,
          style: TextStyle(
            fontSize: fontSize,
            height: 1.15,
            color: Colors.white,
          ),
        ),
        textDirection: TextDirection.ltr,
        maxLines: maxLines,
        ellipsis: '…',
        textAlign: maxLines == 1 ? TextAlign.left : TextAlign.center,
      )..layout(minWidth: 0, maxWidth: width);
    });
  }

  void _icon(Canvas canvas, Json item, Rect dst, [double alpha = 1]) {
    final image = images[asString(item['icon'])];
    if (image != null) {
      canvas.drawImageRect(
        image,
        Rect.fromLTWH(
            0, 0, image.width.toDouble(), image.height.toDouble()),
        dst,
        Paint()
          ..filterQuality = FilterQuality.medium
          ..isAntiAlias = true
          ..color = Color.fromRGBO(255, 255, 255, alpha),
      );
      return;
    }
    // Fallback while decoding / no icon: simple folder/file block.
    final isDir = asBool(item['is_dir'], false);
    final paint = Paint()
      ..color = (isDir
              ? const Color.fromRGBO(255, 200, 87, 1)
              : const Color.fromRGBO(190, 190, 205, 1))
          .withValues(alpha: alpha);
    canvas.drawRRect(
      RRect.fromRectAndRadius(
          dst.deflate(dst.width * 0.12), const Radius.circular(4)),
      paint,
    );
  }

  @override
  void paint(Canvas canvas, Size size) {
    canvas.clipRect(Offset.zero & size);
    final off = offset.value.clamp(0.0, math.max(0.0, maxOffset));
    final sel = selected.value;
    final hover = hoverIndex.value;
    final fillSel = Paint()..color = kAccent.withValues(alpha: 0.35);
    final fillHover = Paint()
      ..color = Colors.white.withValues(alpha: 0.07);
    final borderSel = Paint()
      ..color = kAccent.withValues(alpha: 0.8)
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1;

    if (listView) {
      final rowIcon = (iconSize * 0.6).clamp(18, 36).toDouble();
      final first = math.max(0, ((off - 6) / rowHeight).floor());
      final last = math.min(
          items.length - 1, ((off + size.height) / rowHeight).ceil());
      for (var i = first; i <= last; i++) {
        final item = items[i];
        final y = 6 + i * rowHeight - off;
        final rect = Rect.fromLTWH(6, y, size.width - 12, rowHeight);
        if (asString(item['path']) == sel) {
          canvas.drawRRect(
              RRect.fromRectAndRadius(rect, const Radius.circular(6)),
              fillSel);
        } else if (i == hover) {
          canvas.drawRRect(
              RRect.fromRectAndRadius(rect, const Radius.circular(6)),
              fillHover);
        }
        _icon(
            canvas,
            item,
            Rect.fromLTWH(14, y + (rowHeight - rowIcon) / 2, rowIcon,
                rowIcon));
        final tp = _label(asString(item['name']),
            size.width - 14 - rowIcon - 24, 13, 1);
        tp.paint(canvas,
            Offset(14 + rowIcon + 10, y + (rowHeight - tp.height) / 2));
      }
    } else {
      final cols = picketCols(size.width, cellWidth);
      final cw = picketCellW(size.width, cellWidth);
      final pitchY = cellHeight + 2;
      final firstRow = math.max(0, ((off - 6) / pitchY).floor());
      final lastRow =
          ((off + size.height) / pitchY).ceil();
      for (var row = firstRow; row <= lastRow; row++) {
        for (var col = 0; col < cols; col++) {
          final i = row * cols + col;
          if (i >= items.length) break;
          final item = items[i];
          final x = 6 + col * (cw + 2);
          final y = 6 + row * pitchY - off;
          final rect = Rect.fromLTWH(x + 2, y + 2, cw - 4, cellHeight - 4);
          if (asString(item['path']) == sel) {
            final rr =
                RRect.fromRectAndRadius(rect, const Radius.circular(8));
            canvas.drawRRect(rr, fillSel);
            canvas.drawRRect(rr, borderSel);
          } else if (i == hover) {
            canvas.drawRRect(
                RRect.fromRectAndRadius(rect, const Radius.circular(8)),
                fillHover);
          }
          _icon(
              canvas,
              item,
              Rect.fromLTWH(x + (cw - iconSize) / 2, y + 8, iconSize,
                  iconSize));
          if (showTitles) {
            final tp = _label(asString(item['name']), cw - 8, 11, 2);
            tp.paint(canvas,
                Offset(x + (cw - tp.width) / 2, y + 8 + iconSize + 4));
          }
        }
      }
    }

    // Dragged icon rides the cursor.
    final dp = dragPos.value;
    final di = dragItem();
    if (dp != null && di != null) {
      _icon(
          canvas,
          di,
          Rect.fromLTWH(dp.dx - iconSize / 2, dp.dy - iconSize / 2,
              iconSize, iconSize),
          0.85);
      if (showTitles) {
        final tp = _label(asString(di['name']), cellWidth - 8, 11, 2);
        tp.paint(
            canvas,
            Offset(dp.dx - tp.width / 2,
                dp.dy + iconSize / 2 + 4));
      }
    }

    if (showScrollbar && maxOffset > 0) {
      final thumbH =
          math.max(36.0, size.height * size.height / (size.height + maxOffset));
      final thumbY = (size.height - thumbH) * (off / maxOffset);
      canvas.drawRRect(
        RRect.fromRectAndRadius(
            Rect.fromLTWH(size.width - 9, thumbY + 2, 6, thumbH - 4),
            const Radius.circular(3)),
        Paint()..color = Colors.white.withValues(alpha: 0.35),
      );
    }
  }

  @override
  bool shouldRepaint(_ItemsPainter old) =>
      !identical(items, old.items) ||
      iconSize != old.iconSize ||
      showTitles != old.showTitles ||
      listView != old.listView ||
      showScrollbar != old.showScrollbar ||
      maxOffset != old.maxOffset;
}


// ---------------------------------------------------------------------------
// Diagnostics log: frame build/raster times per interaction, so
// smoothness claims come with numbers. Lightweight: timings are
// collected in memory only while an interaction runs, aggregated,
// and appended as one line to diagnostics.log in the config dir
// (Settings > About can open/copy it). Idle pickets log nothing.
// ---------------------------------------------------------------------------

String diagnosticsLogPath() {
  final appData = Platform.environment['APPDATA'];
  if (appData != null && appData.isNotEmpty) {
    return '$appData\\Picket\\diagnostics.log';
  }
  return '${Directory.systemTemp.path}\\picket-diagnostics.log';
}

final List<String> _diagPending = <String>[];
Timer? _diagFlushTimer;

/// Write buffered diagnostics now. Capture-all must flush before
/// asking the host for desktop shots: the host ends this settings
/// process, which would otherwise lose the last ~500ms of lines
/// (Layout/About) and make a finished run look truncated.
Future<void> flushDiagLog() async {
  _diagFlushTimer?.cancel();
  _diagFlushTimer = null;
  if (_diagPending.isEmpty) return;
  final lines = List<String>.of(_diagPending);
  _diagPending.clear();
  try {
    final file = File(diagnosticsLogPath());
    await file.parent.create(recursive: true);
    if (await file.exists() && await file.length() > 1000000) {
      await file.writeAsString(''); // rotate: keep it shareable
    }
    await file.writeAsString('${lines.join('\n')}\n',
        mode: FileMode.append, flush: true);
  } catch (_) {}
}

/// UI freeze watchdog decision: a frame stall over 2s
/// logs once, repeats inside 60s dedupe (one freeze can
/// deliver a burst of long frames). Pure, clock injectable.
class UiStallWatchdog {
  UiStallWatchdog({
    this.threshold = const Duration(seconds: 2),
    this.dedupeWindow = const Duration(seconds: 60),
  });
  final Duration threshold;
  final Duration dedupeWindow;
  DateTime? _lastLoggedAt;
  int suppressed = 0;

  bool allow(Duration stall, DateTime now) {
    if (stall <= threshold) return false;
    if (_lastLoggedAt != null &&
        now.difference(_lastLoggedAt!) < dedupeWindow) {
      suppressed++;
      return false;
    }
    _lastLoggedAt = now;
    return true;
  }
}

final UiStallWatchdog _stallWatchdog = UiStallWatchdog();

/// Frame-timing freeze watchdog for every window process
/// (picket + settings): a stall over 2s logs once.
void stallTimingsCallback(List<FrameTiming> timings) {
  for (final t in timings) {
    if (_stallWatchdog.allow(t.totalSpan, DateTime.now())) {
      diagLog('${DateTime.now().toIso8601String()} '
          'ui freeze watchdog: frame stall '
          '${t.totalSpan.inMilliseconds}ms (>2000ms, '
          'build=${t.buildDuration.inMilliseconds}ms '
          'raster=${t.rasterDuration.inMilliseconds}ms '
          'mode=$_windowMode id=$_windowId); logged once, '
          'repeats deduped 60s');
    }
  }
}

/// Latest host health line seen in settings state, for
/// crash reports written outside the widget tree.
String _lastHealthLine = '';

void diagLog(String line) {
  _diagPending.add(sanitizeDiagLine(line));
  _diagFlushTimer ??= Timer(const Duration(milliseconds: 500), () {
    _diagFlushTimer = null;
    unawaited(flushDiagLog());
  });
}

/// Synchronous diagnostics write for paths about to exit.
void diagLogSync(String line) {
  try {
    final file = File(diagnosticsLogPath());
    file.parent.createSync(recursive: true);
    file.writeAsStringSync(
        '${DateTime.now().toIso8601String()} ${sanitizeDiagLine(line)}\n',
        mode: FileMode.append, flush: true);
  } catch (_) {}
}

/// No usernames/home paths or IPs in diagnostics.
/// Patterns compiled once: this runs on every log line.
final _diagUserPathRe = RegExp(r'([\\/]Users[\\/])[^\\/\s]+');
final _diagIpv4Re = RegExp(r'\b(\d{1,3}\.){3}\d{1,3}\b');

String sanitizeDiagLine(String line) {
  var s = line.replaceAll(_diagUserPathRe, r'$1[user]');
  s = s.replaceAllMapped(_diagIpv4Re,
      (m) => m.group(0) == '127.0.0.1' ? m.group(0)! : '[ip]');
  return s;
}

/// Navigation/action outcome logging throttle: an identical
/// line inside the window is suppressed (double-tap, capture
/// sweep), a different line always logs. Pure for tests.
bool shouldLogNavAction({
  required String lastKey,
  required int lastMs,
  required String key,
  required int nowMs,
  int windowMs = 1000,
}) {
  if (key != lastKey) return true;
  return nowMs - lastMs >= windowMs;
}

/// Warning when a selected tab has no matching content page
/// (or is out of range) — the tab/content mismatch that would
/// otherwise show Welcome under another label silently.
String? navMismatchWarning({
  required int selectedIndex,
  required List<String> tabTitles,
  required List<String> contentTitles,
}) {
  if (selectedIndex < 0 || selectedIndex >= tabTitles.length) {
    return 'nav mismatch: selected tab $selectedIndex '
        'outside 0..${tabTitles.length - 1}';
  }
  final title = tabTitles[selectedIndex];
  if (!contentTitles.contains(title)) {
    return 'nav mismatch: tab "$title" has no content page';
  }
  return null;
}

// "Send log" (Settings > About): a prefilled GitHub issue draft
// opened in the browser. The app uploads nothing and holds no
// token — the user reviews the draft and submits it themselves.
// The log rides in the URL, so only the newest lines that fit a
// conservative length budget go in, with a second redaction
// pass (credentials, camera URLs, UNC hosts) on top of the
// write-time sanitizing.
final _sendSecretRe = RegExp(
    r'(password|passwd|token|secret|authorization|api[_-]?key)[^\s]*',
    caseSensitive: false);
final _sendRtspRe = RegExp(r'rtsp://[^\s"'
    "'"
    r']+',
    caseSensitive: false);
final _sendUserinfoRe = RegExp(r'://[^/\s:@]+:[^/\s@]+@');
final _sendUncRe = RegExp(r'\\\\[^\\/\s]+\\');

String _sanitizeForSend(String line) {
  var s = sanitizeDiagLine(line);
  s = s.replaceAllMapped(_sendSecretRe, (m) => '${m.group(1)}=<redacted>');
  s = s.replaceAll(_sendRtspRe, 'rtsp://[redacted]');
  s = s.replaceAll(_sendUserinfoRe, '://[redacted]@');
  s = s.replaceAll(_sendUncRe, r'\\<host>\');
  return s.replaceAll('```', "'''");
}

/// Prefilled new-issue URL carrying the tail of [log]. The
/// encoded URL never exceeds 6000 characters — safe for every
/// browser/handler in the chain, still dozens of log lines.
/// Newest ~24k chars for Copy log, whole lines, with a
/// copied-at header. Copying the whole log put the newest
/// lines at the tail, where paste targets truncate — every
/// paste showed the oldest head.
String diagnosticsCopyText(String log,
    {DateTime? now, String healthLine = ''}) {
  if (log.isEmpty) return '';
  final health = healthLine.trim();
  final header = '${health.isEmpty ? '' : '$health\n'}'
      'Picket diagnostics (copied '
      '${(now ?? DateTime.now()).toIso8601String()}, newest ';
  final lines = log.split('\n');
  var start = lines.length;
  var chars = 0;
  // Whole lines within ~24k including the health + header.
  final budget = 24000 - header.length - 32;
  while (start > 0 && chars + lines[start - 1].length + 1 <= budget) {
    start--;
    chars += lines[start].length + 1;
  }
  final kept = lines.length - start;
  return '$header$kept of '
      '${lines.length} lines)\n${lines.sublist(start).join('\n')}';
}

String sendLogIssueUrl(String log, String version,
    {String healthLine = ''}) {
  const maxUrl = 6000;
  final base = 'https://github.com/shawnrodis/Picket/issues/new'
      '?title=${Uri.encodeComponent('Log report (Picket $version)')}'
      '&body=';
  String body(String tail, bool truncated) =>
      'What happened:\n\n\n---\n'
      'Picket $version\n'
      'OS: ${Platform.operatingSystem} ${Platform.operatingSystemVersion}\n\n'
      'Diagnostics log${truncated ? ' (newest lines only)' : ''}:\n'
      '```\n${healthLine.trim().isEmpty ? '' : '${healthLine.trim()}\n'}'
      '$tail\n```\n';
  final lines = log
      .split('\n')
      .map(_sanitizeForSend)
      .toList();
  if (lines.isEmpty || (lines.length == 1 && lines.single.isEmpty)) {
    lines
      ..clear()
      ..add('(log is empty)');
  }
  final kept = <String>[];
  var truncated = false;
  for (final line in lines.reversed) {
    final trial = <String>[line, ...kept].join('\n');
    if (base.length + Uri.encodeComponent(body(trial, true)).length <=
        maxUrl) {
      kept.insert(0, line);
    } else {
      truncated = true;
      if (kept.isEmpty) {
        // One line alone overflows: keep its tail.
        var tail = line;
        while (tail.isNotEmpty &&
            base.length + Uri.encodeComponent(body(tail, true)).length >
                maxUrl) {
          tail = tail.substring(tail.length ~/ 8 + 1);
        }
        return '$base${Uri.encodeComponent(body(tail, true))}';
      }
      break;
    }
  }
  if (kept.length < lines.length) truncated = true;
  return '$base${Uri.encodeComponent(body(kept.join('\n'), truncated))}';
}

String _downloadsDir = '';
String _appVersion = '1.3.0';
String _windowMode = 'picket';
int _windowId = 0;
int _lastMalformedLogMs = 0;
bool _crashHandlersInstalled = false;

void installCrashHandlers() {
  if (_crashHandlersInstalled) return;
  _crashHandlersInstalled = true;
  final previous = FlutterError.onError;
  FlutterError.onError = (FlutterErrorDetails details) {
    writeCrashReport('flutter', details.exception, details.stack);
    previous?.call(details);
  };
  ui.PlatformDispatcher.instance.onError = (Object error, StackTrace stack) {
    writeCrashReport('platform', error, stack);
    // Not handled: original crash/respawn behaviour stands.
    return false;
  };
}

/// Timestamped crash report in the real Downloads folder
/// (host-supplied known-folder path; USERPROFILE fallback),
/// never overwriting, plus a diagnostics line naming the file.
void writeCrashReport(String kind, Object error, StackTrace? stack) {
  try {
    var dir = _downloadsDir;
    if (dir.isEmpty) {
      final profile = Platform.environment['USERPROFILE'] ?? '';
      dir = profile.isEmpty
          ? Directory.systemTemp.path
          : '$profile\\Downloads';
    }
    Directory(dir).createSync(recursive: true);
    final now = DateTime.now();
    String two(int v) => v.toString().padLeft(2, '0');
    final stamp = '${now.year}${two(now.month)}${two(now.day)}-'
        '${two(now.hour)}${two(now.minute)}${two(now.second)}-'
        '${now.millisecond.toString().padLeft(3, '0')}';
    File? file;
    for (var n = 0; n < 100; n++) {
      final name = n == 0
          ? 'Picket-crash-$stamp.log'
          : 'Picket-crash-$stamp-$n.log';
      final candidate = File('$dir\\$name');
      if (!candidate.existsSync()) {
        file = candidate;
        break;
      }
    }
    if (file == null) return;
    var tail = '';
    try {
      final lines = File(diagnosticsLogPath()).readAsLinesSync();
      tail = lines.skip(lines.length > 200 ? lines.length - 200 : 0)
          .join('\n');
    } catch (_) {}
    final health = _lastHealthLine.isNotEmpty
        ? _lastHealthLine
        : 'health: app=Picket version=$_appVersion '
            'build=unknown os=${Platform.operatingSystem} '
            '${Platform.operatingSystemVersion} '
            'uptime=unknown update=unknown';
    final body = '$health\n'
        'Picket crash report\n'
        'time: ${now.toIso8601String()}\n'
        'version: $_appVersion\n'
        'os: ${Platform.operatingSystem} ${Platform.operatingSystemVersion}\n'
        'kind: $kind\n'
        'window: mode=$_windowMode id=$_windowId\n'
        'detail: ${sanitizeDiagLine(error.toString())}\n'
        '\nstack:\n${sanitizeDiagLine(stack?.toString() ?? '(none)')}\n'
        '\nrecent diagnostics log:\n${sanitizeDiagLine(tail)}\n';
    file.writeAsStringSync(body, flush: true);
    diagLogSync('crash: $kind — report written to '
        'Downloads/${file.uri.pathSegments.last}');
  } catch (_) {}
}

class DiagSession {
  DiagSession(this.picketName);

  final String Function() picketName;
  bool enabled = true;
  String? _kind;
  DateTime? _start;
  final List<FrameTiming> _frames = <FrameTiming>[];
  final List<String> _marks = <String>[];

  bool get active => _kind != null;

  void begin(String kind) {
    if (!enabled || _kind == kind) return;
    end();
    _kind = kind;
    _start = DateTime.now();
    _frames.clear();
    _marks.clear();
  }

  void addTimings(List<FrameTiming> timings) {
    if (!enabled || _kind == null) return;
    _frames.addAll(timings);
    if (_frames.length > 4000) {
      _frames.removeRange(0, _frames.length - 4000);
    }
  }

  /// Staging timestamp within the active session (ms since begin).
  void mark(String name) {
    final start = _start;
    if (!enabled || _kind == null || start == null) return;
    _marks.add('$name@${DateTime.now().difference(start).inMilliseconds}ms');
  }

  void event(String kind, [String detail = '']) {
    if (!enabled) return;
    diagLog('${DateTime.now().toIso8601String()} '
        'picket="${picketName()}" event=$kind'
        '${detail.isEmpty ? '' : ' $detail'}');
  }

  static String _stats(List<double> values) {
    if (values.isEmpty) return 'avg=0 p95=0 max=0';
    final sorted = List<double>.of(values)..sort();
    final avg = values.reduce((a, b) => a + b) / values.length;
    final p95 = sorted[((sorted.length - 1) * 0.95).round()];
    String f(double v) => v.toStringAsFixed(2);
    return 'avg=${f(avg)} p95=${f(p95)} max=${f(sorted.last)}';
  }

  void end() {
    final kind = _kind;
    final start = _start;
    if (kind == null || start == null) return;
    _kind = null;
    _start = null;
    final durMs = DateTime.now().difference(start).inMilliseconds;
    final frames = List<FrameTiming>.of(_frames);
    _frames.clear();
    double ms(Duration d) => d.inMicroseconds / 1000;
    final build = frames.map((t) => ms(t.buildDuration)).toList();
    final raster = frames.map((t) => ms(t.rasterDuration)).toList();
    final total = frames.map((t) => ms(t.totalSpan)).toList();
    final dropped = total.where((t) => t > 9).length;
    final jank = total.where((t) => t > 16.7).length;
    final fps = durMs > 0 ? frames.length * 1000 / durMs : 0;
    diagLog('${start.toIso8601String()} picket="${picketName()}" '
        'kind=$kind dur=${durMs}ms frames=${frames.length} '
        'fps=${fps.toStringAsFixed(0)} '
        'buildMs[${_stats(build)}] rasterMs[${_stats(raster)}] '
        'totalMs[${_stats(total)}] '
        'dropped(>9ms)=$dropped jank(>16.7ms)=$jank'
        '${_marks.isEmpty ? '' : ' stages[${_marks.join(' ')}]'}');
  }
}

class PicketPage extends StatefulWidget {
  const PicketPage({super.key, required this.host, required this.state});

  final Host host;
  final Json? state;

  @override
  State<PicketPage> createState() => _PicketPageState();
}

class _PicketPageState extends State<PicketPage>
    with TickerProviderStateMixin, WidgetsBindingObserver {
  // Scroll state for the custom-painted items surface. The offset
  // is a notifier feeding the painter directly: a scroll frame
  // rebuilds no widgets and lays out nothing.
  final ValueNotifier<double> _offset = ValueNotifier<double>(0);
  final ValueNotifier<int> _paintVersion = ValueNotifier<int>(0);
  final ValueNotifier<int> _hoverIndex = ValueNotifier<int>(-1);
  final ValueNotifier<Offset?> _dragPos = ValueNotifier<Offset?>(null);
  final Map<String, ui.Image> _iconImages = <String, ui.Image>{};
  final Map<String, TextPainter> _labelPainters =
      <String, TextPainter>{};
  Size _viewportSize = Size.zero;
  double _maxOffset = 0;
  Json? _dragItem;
  Offset? _ptrDown;
  int? _ptrId;
  PointerDeviceKind? _ptrKind;
  int _ptrIndex = -1;
  bool _ptrScrolling = false;
  bool _ptrDraggingIcon = false;
  bool _ptrScrollbar = false;
  double _ptrStartOffset = 0;
  VelocityTracker? _velocityTracker;
  final FocusNode _focus = FocusNode();
  final TextEditingController _filter = TextEditingController();

  bool _hover = false;
  bool _hoverExpanded = false;
  bool _menuOpen = false;
  // True while a closed menu's exit animation may still be
  // painting; collapsing into it left an empty pill behind
  // the title bar sometimes.
  bool _menuSettling = false;
  // True between a resize-zone press and the geometry report
  // that ends the native sizing loop: hover-collapse must not
  // roll the picket up mid-drag.
  bool _resizing = false;
  String? _combinePromptFor;
  int _lastWheelMs = 0;
  int _collapseNonce = 0;
  Timer? _collapseTimer;
  Timer? _filterTimer;
  Timer? _settleTimer;
  Timer? _diagEndTimer;
  bool _revealSawAnimating = false;
  double? _revealH;
  int _collapseNowNonce = 0;
  int _expandGrantNonce = 0;
  bool _waitingExpand = false;
  Timer? _hoverIntentTimer;
  Timer? _displayResyncTimer;
  String _lastMetricsSig = '';

  // Selection is a notifier so selecting an icon rebuilds only the
  // two affected cells, not the whole grid.
  final ValueNotifier<String?> _selected = ValueNotifier<String?>(null);
  String? get _selectedPath => _selected.value;
  set _selectedPath(String? v) => _selected.value = v;

  // Wheel scrolling: ticks move a target, displayed offset follows
  // with a critically-damped spring (see WheelChase). The Ticker is
  // driven by the engine's vsync (DWM), so frames pace at the
  // monitor's max refresh — 165 Hz on the main display, no 60 fps
  // cap anywhere in the runner or Dart side.
  WheelChase? _chase;
  late final DiagSession _diag =
      DiagSession(() => asString(_fence['title'], 'Picket'));
  Ticker? _chaseTicker;
  String _precachedIcons = '';
  int _precacheDecode = 0;
  // Idle rendering: window hidden (minimized) vs merely
  // unfocused, and the last widget visibility told to host.
  bool _windowHidden = false;
  bool? _reportedWidgetVisible;
  bool _visibilityReportScheduled = false;
  Duration? _lastChaseTick;

  // Rollup expand/collapse height animation (ease, vsync-paced).
  AnimationController? _heightAnim;
  Animation<double>? _heightTween;
  double _gridWidth = 0;

  int _snapSides = 0;
  int _settleSides = 0;
  double _settleOpacity = 0;

  // Last geometry the native window is known to have (sent by us, or
  // reported back after a native drag/resize). setGeometry is only called
  // when the desired geometry differs from this, so we never fight a drag.
  double? _knownX;
  double? _knownY;
  double? _knownW;
  double? _knownH;
  bool? _lastPeek;
  bool? _lastRaised;
  bool? _lastLocked;
  String? _lastPortalDir;
  Offset _menuAnchor = Offset.zero;
  Offset? _titleDownPos;
  DateTime? _titleDownAt;
  bool _titleDragStarted = false;

  Json get _state => widget.state ?? const <String, dynamic>{};
  Json get _fence => asJson(_state['fence']);
  Json get _style => asJson(_state['style']);
  List<dynamic> get _items => asList(_state['items']);
  Json? get _portal =>
      _state['portal'] is Map ? asJson(_state['portal']) : null;

  bool get _rolled => asBool(_fence['rolled_up'], false);
  bool get _rollupEnabled => asBool(_style['rollup_enabled'], true);
  // Server mode: no animations, widget data paused (host-side).
  bool get _serverMode => asBool(_style['server_mode'], false);
  bool get _locked =>
      asBool(_fence['locked'], false) || asBool(_style['lock_all'], false);
  bool get _keepOpen => asBool(_fence['keep_open'], false);
  bool get _expanded =>
      _keepOpen || !_rolled || _hoverExpanded ||
      asBool(_fence['force_expanded'], false);
  bool get _displayExpanded =>
      _expanded || (_heightAnim?.isAnimating ?? false);
  double get _fullHeight => asDouble(_fence['h'], 300);
  // Window geometry is physical px; the titlebar widget is
  // kTitlebarHeight logical px, so a rolled window must be
  // kTitlebarHeight * dpr physical px tall. Passing 34 physical
  // at 200% DPI gave a 17-logical-px window and clipped/sunk
  // title text.
  double get _viewDpr =>
      ui.PlatformDispatcher.instance.views.first.devicePixelRatio;
  // Authoritative DPI from the host (monitor containing this
  // picket). Flutter's view dpr can go stale at another
  // monitor's scale (log 2026-12-23: nativeDpi=96 but dpr=1.75
  // on some pickets, 1.0 on others -> 126px vs 72px title bars
  // on the same screen). Geometry uses the host value;
  // rendering compensates by host/view so physical size is
  // identical whatever the view believes.
  double get _dpr =>
      asDouble(_state['dpiScale'], _viewDpr).clamp(0.5, 4).toDouble();
  double get _renderScale => _uiScale * _dpr / _viewDpr;
  // Resolution UI scale from the host (1.0 at the authored
  // resolution): geometry and UI scale together across
  // resolution changes at the same DPI (Parsec vs local).
  double get _uiScale =>
      asDouble(_state['uiScale'], 1).clamp(0.4, 3.5).toDouble();
  String _lastGeomSig = '';
  // Global title-bar height (Personalization slider, all pickets).
  double get _titlebarHeight =>
      asDouble(_style['titlebar_height'], kTitlebarHeight)
          .clamp(28, 72)
          .toDouble();
  double get _titlebarPhysical => _titlebarHeight * _uiScale * _dpr;
  double get _targetHeight => _expanded ? _fullHeight : _titlebarPhysical;
  double get _cornerRadiusPhysical =>
      asDouble(_style['corner_radius'], 10).clamp(0, 32).toDouble() *
      _uiScale *
      _dpr;

  void _send(Json event) => widget.host.send(event);

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _chaseTicker = createTicker(_chaseTick);
    SchedulerBinding.instance.addTimingsCallback(_diag.addTimings);
    _heightAnim = AnimationController(
      vsync: this,
      duration: const Duration(milliseconds: 175),
    )..addListener(_heightAnimTick);
    kWindowChannel.setMethodCallHandler(_onNativeCall);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      _syncFromState();
      _precacheIcons();
    });
  }

  @override
  void didUpdateWidget(PicketPage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!identical(oldWidget.state, widget.state)) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) {
          final sig = 'uiScale=$_uiScale hostDpr=$_dpr viewDpr=$_viewDpr renderScale=$_renderScale iconSize=$_iconSize titlebarH=$_titlebarHeight '
              'rect=${_fence['x']},${_fence['y']} '
              '${_fence['w']}x${_fence['h']} '
              'titlebarPhys=$_titlebarPhysical';
          if (sig != _lastGeomSig) {
            _diag.event('geom-state', sig);
            _lastGeomSig = sig;
          }
          _syncFromState();
          _precacheIcons();
          _maybePromptCombine();
          final nonce = asInt(_state['collapseNonce'], 0);
          if (nonce != _collapseNonce) {
            _collapseNonce = nonce;
            // Empty-desktop click closes the hamburger menu
            // too: its barrier only covers this window, so
            // clicks outside never reached it.
            if (_menuOpen && Navigator.of(context).canPop()) {
              _diag.event('menu-close-desktop-click');
              Navigator.of(context).pop();
            }
            if (_hoverExpanded && !_keepOpen) {
              setState(() => _hoverExpanded = false);
              _syncHeightOnly();
            }
            // Empty-desktop click also unselects any selected
            // icon, like clicking blank space in Explorer.
            if (_selectedPath != null) {
              _diag.event('deselect-desktop-click',
                  'path=$_selectedPath');
              _selectedPath = null;
            }
          }
          // Host sequencing: another picket wants to open, so
          // collapse now — the 350ms hover grace is cancelled.
          final cn = asInt(_state['collapseNowNonce'], 0);
          if (cn != 0 && cn != _collapseNowNonce) {
            _collapseNowNonce = cn;
            if (_hoverExpanded && !_keepOpen && !_hover && !_menuOpen) {
              _diag.event('collapse-now');
              _collapseTimer?.cancel();
              setState(() => _hoverExpanded = false);
              _syncHeightOnly();
            }
          }
          // Granted only after the previous picket's closing
          // animation reported done.
          final gn = asInt(_state['expandGrantNonce'], 0);
          if (gn != 0 && gn != _expandGrantNonce) {
            _expandGrantNonce = gn;
            if (_waitingExpand) {
              _waitingExpand = false;
              if (_hover && _rolled && _rollupEnabled &&
                  !_hoverExpanded) {
                _diag.event('expand-grant');
                setState(() => _hoverExpanded = true);
                _beginExpandReveal();
              }
            }
          }
        }
      });
    }
  }

  @override
  void dispose() {
    _collapseTimer?.cancel();
    _hoverIntentTimer?.cancel();
    _displayResyncTimer?.cancel();
    WidgetsBinding.instance.removeObserver(this);
    _diagEndTimer?.cancel();
    _filterTimer?.cancel();
    _settleTimer?.cancel();
    SchedulerBinding.instance.removeTimingsCallback(_diag.addTimings);
    _diag.end();
    _chaseTicker?.dispose();
    _heightAnim?.dispose();
    _selected.dispose();
    _offset.dispose();
    _paintVersion.dispose();
    _hoverIndex.dispose();
    _dragPos.dispose();
    for (final image in _iconImages.values) {
      image.dispose();
    }
    _focus.dispose();
    _filter.dispose();
    kWindowChannel.setMethodCallHandler(null);
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    final hidden = lifecycleHidden(state);
    if (hidden == _windowHidden) return;
    _windowHidden = hidden;
    _diag.event(hidden ? 'window-hidden' : 'window-visible',
        IdleCounters.line);
    // Instant wake on show; suspend feed demand on hide.
    _reportWidgetVisibility();
    if (!hidden && mounted) setState(() {});
  }

  /// Tell the host whether this widget picket is expanded
  /// and on screen, so its Homestead feed poll (and the
  /// camera demand behind it) runs only then. Change-only.
  void _reportWidgetVisibility() {
    if (!asBool(_fence['widget'], false)) return;
    final visible = _displayExpanded && !_windowHidden &&
        asBool(_state['visible'], true);
    if (visible == _reportedWidgetVisible) return;
    _reportedWidgetVisible = visible;
    IdleCounters.visibilityReports++;
    _send(<String, dynamic>{
      'type': 'widgetVisibility',
      'visible': visible,
    });
  }

  void _scheduleVisibilityReport() {
    if (_visibilityReportScheduled) return;
    _visibilityReportScheduled = true;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      _visibilityReportScheduled = false;
      if (mounted) _reportWidgetVisibility();
    });
  }

  @override
  void didChangeMetrics() {
    final view = ui.PlatformDispatcher.instance.views.first;
    final sig = 'dpr=${view.devicePixelRatio} '
        'physical=${view.physicalSize} uiScale=$_uiScale';
    if (sig != _lastMetricsSig) {
      _lastMetricsSig = sig;
      _diag.event('metrics-change', sig);
      _scheduleDisplayResync('metrics');
    }
  }

  // Wake/display/DPI change: Flutter can keep the secondary
  // monitor's 175% DPR after the window is back on the 100%
  // primary (log 22:42: uiScale=1.0 dpr=1.75 titlebar=126),
  // blowing the whole UI up. Reassert host physical geometry
  // and force a redraw once displays settle; log scale before
  // and after so the next wake is diagnosable.
  void _scheduleDisplayResync(String reason,
      [Map<String, dynamic> args = const <String, dynamic>{}]) {
    _diag.event('display-resync',
        'reason=$reason nativeDpi=${args['dpi']} hostDpr=$_dpr viewDpr=$_viewDpr renderScale=$_renderScale iconSize=$_iconSize '
        'uiScale=$_uiScale rect=${args['x']},${args['y']} '
        '${args['w']}x${args['h']} titlebarPhys=$_titlebarPhysical');
    _displayResyncTimer?.cancel();
    _displayResyncTimer =
        Timer(const Duration(milliseconds: 400), () {
      if (!mounted) return;
      _knownX = null;
      _knownY = null;
      _knownW = null;
      _knownH = null;
      _syncFromState();
      nativeCall('refreshDpi', const <String, dynamic>{});
      nativeCall('forceRedraw', const <String, dynamic>{});
      setState(() {});
      Timer(const Duration(milliseconds: 300), () {
        if (!mounted) return;
        setState(() {});
        _diag.event('display-resync-done',
            'reason=$reason hostDpr=$_dpr viewDpr=$_viewDpr renderScale=$_renderScale iconSize=$_iconSize uiScale=$_uiScale '
            'titlebarPhys=$_titlebarPhysical');
      });
    });
  }

  Future<dynamic> _onNativeCall(MethodCall call) async {
    final args = asJson(call.arguments);
    switch (call.method) {
      case 'geometry':
        final x = asDouble(args['x'], asDouble(_fence['x'], 0));
        final y = asDouble(args['y'], asDouble(_fence['y'], 0));
        final w = asDouble(args['w'], asDouble(_fence['w'], 400));
        final h = asDouble(args['h'], _targetHeight);
        final prevH = _knownH;
        _knownX = x;
        _knownY = y;
        _knownW = w;
        _knownH = h;
        _resizing = false;
        if (_rolled &&
            !_hoverExpanded &&
            h > _titlebarPhysical + 8 &&
            (prevH == null || (h - prevH).abs() > 2)) {
          // Bottom-edge drag on a rolled picket expands it for real.
          _hoverExpanded = false;
          _send(<String, dynamic>{'type': 'toggleRollup'});
          _send(<String, dynamic>{
            'type': 'geometry',
            'x': x,
            'y': y,
            'w': w,
            'h': h,
          });
        } else {
          // Report full expanded height even while rolled (native h is 34).
          _send(<String, dynamic>{
            'type': 'geometry',
            'x': x,
            'y': y,
            'w': w,
            'h': _expanded ? h : _fullHeight,
          });
        }
      case 'snap':
        final sides = asInt(args['sides'], 0);
        if (sides != _snapSides) {
          _diag.event('snap', 'sides=$sides rect=${args['x']},${args['y']} ${args['w']}x${args['h']} dpi=${args['dpi']}');
        }
        if (mounted) setState(() => _snapSides = sides);
      case 'settle':
        _diag.event('snap-settle', 'sides=${asInt(args['sides'], 0)} rect=${args['x']},${args['y']} ${args['w']}x${args['h']} dpi=${args['dpi']}');
        if (!mounted) return null;
        setState(() {
          // Drag glow ends at release; only the settle flash
          // remains, and it fades out below. (The violet border
          // used to stick on because _snapSides was never cleared.)
          _snapSides = 0;
          _settleSides = asInt(args['sides'], 0);
          _settleOpacity = 1;
        });
        _settleTimer?.cancel();
        if (_serverMode) {
          _settleOpacity = 0;
          _settleSides = 0;
          return null;
        }
        // Decay the settle flash over ~400ms.
        _settleTimer = Timer.periodic(const Duration(milliseconds: 40), (t) {
          if (!mounted) {
            t.cancel();
            return;
          }
          setState(() {
            _settleOpacity -= 0.1;
            if (_settleOpacity <= 0) {
              _settleOpacity = 0;
              _settleSides = 0;
              t.cancel();
            }
          });
        });
      case 'zOrder':
        _diag.event(asString(args['event'], 'z-order'),
            'reason=${args['reason']} peek=${args['peek']} '
            'raised=${args['raised']}');
      case 'displayChanged':
        _scheduleDisplayResync(
            asString(args['reason'], 'display'), args);
      case 'dropped':
        final files = asList(args['files'])
            .map((Object? f) => f.toString())
            .toList();
        if (files.isNotEmpty) {
          _send(<String, dynamic>{'type': 'dropped', 'files': files});
        }
    }
    return null;
  }

  /// Temporary z-raise only while hover-expanded, a menu is
  /// open/settling, or resizing. At rest (rolled or pinned
  /// open) the picket belongs at the very bottom, under every
  /// normal window; native also re-bottoms on a timer if a
  /// click/activation left it floating over an app window.
  void _syncZOrder() {
    final raised =
        _hoverExpanded || _menuOpen || _menuSettling || _resizing;
    if (_lastRaised != raised) {
      _lastRaised = raised;
      // Native logs the actual z-raise/z-lower; logging here
      // too would start the diag flush timer on first build.
      nativeCall('setRaised', <String, dynamic>{'raised': raised});
    }
  }

  /// Push host state that the native window must mirror: geometry (only
  /// when it actually differs), peek, and locked.
  void _syncFromState() {
    if (!mounted || widget.state == null) return;
    final peek = asBool(_state['peek'], false);
    if (_lastPeek != peek) {
      _lastPeek = peek;
      nativeCall('setPeek', <String, dynamic>{'peek': peek});
    }
    final locked = _locked;
    if (_lastLocked != locked) {
      _lastLocked = locked;
      nativeCall('setLocked', <String, dynamic>{'locked': locked});
    }
    final portal = _portal;
    if (portal != null) {
      final dir = asString(portal['dir']);
      if (_lastPortalDir != dir) {
        _lastPortalDir = dir;
        final filter = asString(portal['filter']);
        if (_filter.text != filter) {
          _filter.value = TextEditingValue(
            text: filter,
            selection: TextSelection.collapsed(offset: filter.length),
          );
        }
      }
    }
    _syncZOrder();
    _syncGeometry();
  }

  bool _revealAnimating = false;

  void _syncGeometry() {
    if (widget.state == null) return;
    final x = asDouble(_fence['x'], 0);
    final y = asDouble(_fence['y'], 0);
    final w = asDouble(_fence['w'], 400);
    final h = _targetHeight;
    bool differs(double? known, double want) =>
        known == null || (known - want).abs() > 0.5;
    if (differs(_knownX, x) || differs(_knownY, y) || differs(_knownW, w)) {
      _knownX = x;
      _knownY = y;
      _knownW = w;
      _knownH = _revealAnimating ? _fullHeight : h;
      nativeCall('setGeometry', <String, dynamic>{
        'x': x,
        'y': y,
        'w': w,
        'h': _knownH,
      });
    } else if (differs(_knownH, h) && !_revealAnimating) {
      // Pin/unpin from host state: same clip-reveal as hover.
      if (_knownH == null) {
        _knownH = h;
        nativeCall('setGeometryReveal', <String, dynamic>{
          'x': x, 'y': y, 'w': w, 'h': h,
          'reveal': h, 'radius': _cornerRadiusPhysical,
        });
      } else {
        _animateReveal(_expanded);
      }
    }
  }

  /// Expand/collapse as a clip reveal, never a resize: the window
  /// jumps to full height once and a native window region eases
  /// open over it. Resizing the window per frame made the ANGLE
  /// surface stretch icons vertically and step through relayouts;
  /// a region clip costs nothing and content never distorts.
  void _animateReveal(bool expand) {
    if (_serverMode) {
      // No animation: jump straight to the final geometry and
      // report done so host sequencing never waits on us.
      _send(<String, dynamic>{
        'type': 'animStart', 'kind': expand ? 'expand' : 'collapse'});
      _knownX ??= asDouble(_fence['x'], 0);
      _knownY ??= asDouble(_fence['y'], 0);
      _knownW ??= asDouble(_fence['w'], 400);
      _knownH = expand ? _fullHeight : _titlebarPhysical;
      _revealH = null;
      _revealAnimating = false;
      nativeCall('setGeometryReveal', <String, dynamic>{
        'x': _knownX, 'y': _knownY, 'w': _knownW, 'h': _knownH,
        'reveal': _knownH, 'radius': _cornerRadiusPhysical,
      });
      _send(<String, dynamic>{
        'type': 'animDone', 'kind': expand ? 'expand' : 'collapse'});
      if (mounted) setState(() {});
      return;
    }
    if (!expand && (_menuOpen || _menuSettling || _resizing)) {
      // Never shrink under a menu (or its exit animation):
      // the clipped remnant painted as an empty pill inside
      // the title bar. Retry once the menu has settled.
      _diag.event('collapse-deferred-menu');
      Timer(const Duration(milliseconds: 120), () {
        if (mounted && !_expanded && !_revealAnimating) {
          _animateReveal(false);
        }
      });
      return;
    }
    _send(<String, dynamic>{
      'type': 'animStart', 'kind': expand ? 'expand' : 'collapse'});
    _knownX ??= asDouble(_fence['x'], 0);
    _knownY ??= asDouble(_fence['y'], 0);
    _knownW ??= asDouble(_fence['w'], 400);
    if (_heightAnim == null) return;
    if (expand && !_revealAnimating) {
      _knownH = _fullHeight;
      // One atomic native call: window jumps to full height
      // already clipped to the titlebar. Separate geometry and
      // region calls let a full-height frame flash first —
      // the visible "stage" before the reveal even started.
      nativeCall('setGeometryReveal', <String, dynamic>{
        'x': _knownX, 'y': _knownY, 'w': _knownW, 'h': _fullHeight,
        'reveal': _revealH ?? _titlebarPhysical,
        'radius': _cornerRadiusPhysical,
      });
    }
    _revealAnimating = true;
    if (mounted) setState(() {});
    _revealSawAnimating = false;
    _diagEndTimer?.cancel();
    _diag.begin(expand ? 'expand' : 'collapse');
    _diag.mark('begin');
    _heightTween = Tween<double>(
      // Start from the current reveal height so reversing
      // mid-animation never jumps.
      begin: _revealH ??
          (expand ? _titlebarPhysical : (_knownH ?? _fullHeight)),
      end: expand ? _fullHeight : _titlebarPhysical,
    ).animate(
      CurvedAnimation(parent: _heightAnim!, curve: Curves.easeOutCubic),
    );
    _diag.mark('anim-start');
    unawaited(_heightAnim!.forward(from: 0));
  }

  /// Hover expand: let the content build and lay out at full
  /// height first (clipped by the titlebar-sized window), then
  /// start the reveal next frame. Building the grid in the
  /// same frame as the geometry jump was a visible stage.
  void _beginExpandReveal() {
    if (_revealAnimating) {
      _animateReveal(true); // reverse a collapse in flight
      return;
    }
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && _expanded && !_revealAnimating) {
        _animateReveal(true);
      }
    });
  }

  void _heightAnimTick() {
    final h = _heightTween?.value;
    if (h == null) return;
    _revealH = h;
    if ((_heightAnim?.isAnimating ?? false) && !_revealSawAnimating) {
      _diag.mark('first-frame');
    }
    if (_heightAnim?.isAnimating ?? false) _revealSawAnimating = true;
    // forward(from: 0) notifies listeners synchronously before the
    // ticker starts; treating that first tick as "done" ended the
    // diag session instantly (frames=0 dur=0 in the log).
    final done = _revealSawAnimating &&
        !(_heightAnim?.isAnimating ?? false);
    if (!done) {
      nativeCall('setRevealHeight', <String, dynamic>{
        'h': h, 'radius': _cornerRadiusPhysical,
      });
      return;
    }
    _revealAnimating = false;
    _diag.mark('anim-done');
    // Frame timings are delivered after the frame; give the last
    // ones a moment to land before closing the session.
    _diagEndTimer?.cancel();
    _diagEndTimer = Timer(const Duration(milliseconds: 150), _diag.end);
    if (_expanded) {
      _revealH = null;
      // Keep a rounded region matching the final size instead
      // of clearing it: clearing left square acrylic corners
      // peeking behind the rounded titlebar as an empty pill.
      nativeCall('setRevealHeight', <String, dynamic>{
        'h': _fullHeight, 'radius': _cornerRadiusPhysical,
      });
      _knownH = _fullHeight;
      _send(<String, dynamic>{'type': 'animDone', 'kind': 'expand'});
    } else {
      _revealH = null;
      _knownH = _titlebarPhysical;
      // Atomic shrink + region resize to the titlebar pill,
      // same native call, so no intermediate frame shows a
      // clipped or full picket and no square acrylic blob is
      // left behind the titlebar.
      nativeCall('setGeometryReveal', <String, dynamic>{
        'x': _knownX ?? asDouble(_fence['x'], 0),
        'y': _knownY ?? asDouble(_fence['y'], 0),
        'w': _knownW ?? asDouble(_fence['w'], 400),
        'h': _titlebarPhysical,
        'reveal': _titlebarPhysical,
        'radius': _cornerRadiusPhysical,
      });
      // Actual completion: host may now grant a queued opener.
      _send(<String, dynamic>{'type': 'animDone', 'kind': 'collapse'});
      // The native force-redraw in setGeometryReveal renders
      // the pre-collapse frame; if no fresh frame follows
      // (occluded/idle), a stale menu remnant survives as an
      // empty pill in the title bar. Force clean repaints
      // after the post-collapse frame and once more shortly
      // after, while still rolled.
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted && !_expanded) {
          _diag.event('collapse-cleanup', 'post-frame');
          nativeCall('forceRedraw', const <String, dynamic>{});
        }
      });
      Timer(const Duration(milliseconds: 150), () {
        if (mounted && !_expanded && !_revealAnimating) {
          _diag.event('collapse-cleanup', 'delayed');
          nativeCall('forceRedraw', const <String, dynamic>{});
        }
      });
    }
    if (mounted) setState(() {}); // drop _displayExpanded after collapse
  }

  void _syncHeightOnly() {
    if (_revealAnimating) return;
    final h = _targetHeight;
    if (_knownH != null && (_knownH! - h).abs() <= 0.5) return;
    if (_knownH == null) {
      _knownX ??= asDouble(_fence['x'], 0);
      _knownY ??= asDouble(_fence['y'], 0);
      _knownW ??= asDouble(_fence['w'], 400);
      _knownH = h;
      nativeCall('setGeometryReveal', <String, dynamic>{
        'x': _knownX, 'y': _knownY, 'w': _knownW, 'h': h,
        'reveal': h, 'radius': _cornerRadiusPhysical,
      });
      return;
    }
    _animateReveal(_expanded);
  }

  // Hover only changes pixels when fading is on, or the
  // scrollbar is hover-revealed while expanded. Otherwise
  // track it without rebuilding (full relayout) the picket.
  bool get _hoverVisual => asBool(_style['fade_until_mouseover'], false) ||
      (_displayExpanded && asBool(_style['hide_scrollbars'], true));

  void _onHoverEnter() {
    _diag.event('hover-enter');
    _collapseTimer?.cancel();
    if (!_hover) {
      _hover = true;
      if (_hoverVisual) setState(() {});
    }
    if (_rolled && _rollupEnabled && !_hoverExpanded) {
      // Hover intent: a drive-by across title bars must not
      // open (or, when switching, collapse the current picket).
      // 90ms of dwell, cancelled on exit.
      _hoverIntentTimer?.cancel();
      _hoverIntentTimer =
          Timer(const Duration(milliseconds: 90), _hoverIntentFired);
    }
  }

  void _hoverIntentFired() {
    if (!mounted || !_hover || !_rolled || !_rollupEnabled ||
        _hoverExpanded) {
      return;
    }
    {
      if (asBool(_state['otherHoverOpen'], false) &&
          !_revealAnimating) {
        // Another picket is open or closing: queue with the
        // host and wait for its closing animation to report
        // done. Opening immediately overlapped the close.
        _waitingExpand = true;
        _diag.event('expand-wait');
        _send(<String, dynamic>{'type': 'expandRequest'});
        return;
      }
      _send(<String, dynamic>{'type': 'expandRequest'});
      setState(() => _hoverExpanded = true);
      _beginExpandReveal();
    }
  }

  void _onHoverExit() {
    _diag.event('hover-exit');
    _hoverIntentTimer?.cancel();
    if (_hover) {
      _hover = false;
      if (_hoverVisual) setState(() {});
    }
    if (_waitingExpand) {
      _waitingExpand = false;
      _send(<String, dynamic>{'type': 'hoverExit'});
    }
    _scheduleCollapse();
  }

  void _scheduleCollapse() {
    _collapseTimer?.cancel();
    if (_keepOpen || !_hoverExpanded) return;
    // 350ms grace so brief excursions (menu, scrollbar) don't collapse.
    _collapseTimer = Timer(const Duration(milliseconds: 350), () {
      if (!mounted || _hover || _menuOpen || _menuSettling ||
          _resizing || _keepOpen) return;
      setState(() => _hoverExpanded = false);
      _syncHeightOnly();
    });
  }

  void _toggleRollup() {
    if (!_rollupEnabled) return;
    _hoverExpanded = false;
    _send(<String, dynamic>{'type': 'toggleRollup'});
  }

  // --- Context menu --------------------------------------------------------

  PopupMenuItem<String> _menuItem(
    String value,
    String label, {
    bool checked = false,
    IconData? icon,
  }) {
    return PopupMenuItem<String>(
      value: value,
      height: 34,
      child: Row(
        children: <Widget>[
          SizedBox(
            width: 22,
            child: checked
                ? const Icon(Icons.check, size: 16, color: kAccent)
                : (icon != null ? Icon(icon, size: 16) : null),
          ),
          Text(label, style: const TextStyle(fontSize: 13)),
        ],
      ),
    );
  }

  PopupMenuItem<String> _menuHeader(String label) {
    return PopupMenuItem<String>(
      enabled: false,
      height: 26,
      child: Text(
        label.toUpperCase(),
        style: const TextStyle(
          fontSize: 10,
          letterSpacing: 1.2,
          color: Color.fromRGBO(160, 160, 175, 1),
        ),
      ),
    );
  }

  Future<void> _showMenu() async {
    if (_menuOpen) return;
    _menuOpen = true;
    _diag.event('menu-open', 'expanded=$_expanded');
    // The menu renders inside this window, so a rolled picket
    // (titlebar height) clips it. Auto-expand first, let the
    // reveal finish, then show the full menu.
    if (!_expanded && _rolled && _rollupEnabled) {
      _diag.event('menu-auto-expand');
      _collapseTimer?.cancel();
      _hoverIntentTimer?.cancel();
      _send(<String, dynamic>{'type': 'expandRequest'});
      if (asBool(_state['otherHoverOpen'], false) && !_revealAnimating) {
        // Another picket is open/closing: host grants after its
        // close finishes (grant handler expands us). Wait for
        // that, capped so the menu never hangs.
        _waitingExpand = true;
        final deadline =
            DateTime.now().add(const Duration(milliseconds: 900));
        while (mounted && !_hoverExpanded &&
            DateTime.now().isBefore(deadline)) {
          await Future<void>.delayed(const Duration(milliseconds: 30));
        }
        _waitingExpand = false;
      }
      if (mounted && !_hoverExpanded) {
        setState(() => _hoverExpanded = true);
        _beginExpandReveal();
      }
    }
    // Wait out any reveal in flight so the menu opens at full
    // height, not mid-animation.
    final animDeadline =
        DateTime.now().add(const Duration(milliseconds: 600));
    while (mounted && _revealAnimating &&
        DateTime.now().isBefore(animDeadline)) {
      await Future<void>.delayed(const Duration(milliseconds: 30));
    }
    if (!mounted) {
      _menuOpen = false;
      return;
    }
    final fence = _fence;
    final style = _style;
    final listView = asBool(fence['list_view'], false);
    final iconSize = asDouble(fence['icon_size'], asDouble(style['icon_size'], 40));
    final sort = asString(fence['sort'], 'Name');
    final opacity = fence['opacity'] is num
        ? (fence['opacity'] as num).toDouble()
        : null;
    final tint = fence['tint'] is List ? asRgb(fence['tint'], const [0, 0, 0]) : null;
    final showTitles = asBool(style['show_titles'], true);
    final size = MediaQuery.sizeOf(context);
    String? choice;
    try {
      choice = await showMenu<String>(
        context: context,
        position: RelativeRect.fromRect(
          Rect.fromLTWH(_menuAnchor.dx, _menuAnchor.dy, 0, 0),
          Offset.zero & size,
        ),
        color: const Color.fromRGBO(30, 30, 38, 1),
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(10),
          side: const BorderSide(color: Color.fromRGBO(124, 92, 255, 0.35)),
        ),
        items: <PopupMenuEntry<String>>[
          _menuItem('rename', 'Rename', icon: Icons.edit_outlined),
          const PopupMenuDivider(),
          _menuHeader('View'),
          _menuItem('viewIcons', 'Icons', checked: !listView),
          _menuItem('viewList', 'List', checked: listView),
          for (final s in const <int>[32, 40, 48, 56])
            _menuItem('size$s', 'Icon size $s',
                checked: (iconSize - s).abs() < 0.5),
          _menuItem('titles', 'Show titles', checked: showTitles),
          const PopupMenuDivider(),
          _menuHeader('Sort by'),
          _menuItem('sortName', 'Name', checked: sort == 'Name'),
          _menuItem('sortType', 'Type', checked: sort == 'Type'),
          _menuItem('sortDate', 'Date', checked: sort == 'Date'),
          const PopupMenuDivider(),
          _menuHeader('Opacity'),
          for (final o in const <int>[30, 55, 75, 100])
            _menuItem('opacity$o', '$o%',
                checked: opacity != null && (opacity * 100 - o).abs() < 1),
          _menuItem('opacityReset', 'Reset opacity', checked: opacity == null),
          const PopupMenuDivider(),
          _menuHeader('Tint'),
          _menuItem('tintBlack', 'Black',
              checked: tint != null && rgbEquals(tint, const [0, 0, 0])),
          _menuItem('tintViolet', 'Violet',
              checked: tint != null && rgbEquals(tint, const [38, 28, 64])),
          _menuItem('tintBlue', 'Blue',
              checked: tint != null && rgbEquals(tint, const [16, 32, 54])),
          _menuItem('tintGreen', 'Green',
              checked: tint != null && rgbEquals(tint, const [14, 42, 32])),
          _menuItem('tintRed', 'Red',
              checked: tint != null && rgbEquals(tint, const [54, 20, 24])),
          _menuItem('tintReset', 'Reset tint', checked: tint == null),
          const PopupMenuDivider(),
          _menuItem('rollup', _rolled ? 'Expand' : 'Roll up',
              icon: _rolled ? Icons.expand_more : Icons.expand_less),
          _menuItem('addTab', 'Add tab', icon: Icons.tab_outlined),
          _menuItem('keepOpen', 'Keep open (pin)', checked: _keepOpen, icon: Icons.push_pin_outlined),
          _menuItem('lock', 'Lock position', checked: _locked, icon: _locked ? Icons.lock : Icons.lock_open_outlined),
          _menuItem('delete', 'Delete', icon: Icons.delete_outline),
          _menuItem('configure', 'Configure', icon: Icons.settings_outlined),
        ],
      );
    } finally {
      _menuOpen = false;
      _diag.event('menu-close', choice == null ? 'dismissed' : 'choice');
      // showMenu completes when the route pops, but its exit
      // animation keeps painting briefly. Collapsing during
      // it clipped the remnant into the title bar as an
      // empty pill sometimes. Let it settle, force a clean
      // frame, then collapse.
      _menuSettling = true;
      Timer(const Duration(milliseconds: 320), () {
        _menuSettling = false;
        if (!mounted) return;
        _diag.event('menu-settled');
        setState(() {});
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted) {
            nativeCall('forceRedraw', const <String, dynamic>{});
          }
        });
        if (!_hover) _scheduleCollapse();
      });
    }
    if (!mounted || choice == null) return;
    switch (choice) {
      case 'rename':
        await _renameDialog();
      case 'viewIcons':
        _send(<String, dynamic>{'type': 'listView', 'list': false});
      case 'viewList':
        _send(<String, dynamic>{'type': 'listView', 'list': true});
      case 'titles':
        _send(<String, dynamic>{'type': 'toggleTitles'});
      case 'sortName':
        _send(<String, dynamic>{'type': 'sort', 'mode': 'Name'});
      case 'sortType':
        _send(<String, dynamic>{'type': 'sort', 'mode': 'Type'});
      case 'sortDate':
        _send(<String, dynamic>{'type': 'sort', 'mode': 'Date'});
      case 'opacityReset':
        _send(<String, dynamic>{'type': 'opacity', 'opacity': null});
      case 'tintBlack':
        _send(<String, dynamic>{'type': 'tint', 'tint': <int>[0, 0, 0]});
      case 'tintViolet':
        _send(<String, dynamic>{'type': 'tint', 'tint': <int>[38, 28, 64]});
      case 'tintBlue':
        _send(<String, dynamic>{'type': 'tint', 'tint': <int>[16, 32, 54]});
      case 'tintGreen':
        _send(<String, dynamic>{'type': 'tint', 'tint': <int>[14, 42, 32]});
      case 'tintRed':
        _send(<String, dynamic>{'type': 'tint', 'tint': <int>[54, 20, 24]});
      case 'tintReset':
        _send(<String, dynamic>{'type': 'tint', 'tint': null});
      case 'rollup':
        _toggleRollup();
      case 'addTab':
        if (asBool(_style['tabs_confirm'], true)) {
          final ok = await _confirmDialog(
              'Create a new tab in this picket?');
          if (!ok) break;
        }
        _send(<String, dynamic>{'type': 'addTab'});
      case 'keepOpen':
        _send(<String, dynamic>{'type': 'toggleKeepOpen'});
      case 'lock':
        _send(<String, dynamic>{'type': 'toggleLock'});
      case 'delete':
        _send(<String, dynamic>{'type': 'delete'});
      case 'configure':
        _send(<String, dynamic>{'type': 'configure'});
      default:
        if (choice.startsWith('size')) {
          _send(<String, dynamic>{
            'type': 'iconSize',
            'size': double.parse(choice.substring(4)),
          });
        } else if (choice.startsWith('opacity')) {
          _send(<String, dynamic>{
            'type': 'opacity',
            'opacity': int.parse(choice.substring(7)) / 100,
          });
        }
    }
  }

  /// Right-click on one icon: a menu for that icon only.
  /// (Right-click on empty picket area / titlebar keeps the
  /// picket menu.)
  Future<void> _showIconMenu(Json item) async {
    if (_menuOpen) return;
    _menuOpen = true;
    final path = asString(item['path']);
    _diag.event('icon-menu-open', 'item="${asString(item['name'])}"');
    final size = MediaQuery.sizeOf(context);
    String? choice;
    try {
      choice = await showMenu<String>(
        context: context,
        position: RelativeRect.fromRect(
          Rect.fromLTWH(_menuAnchor.dx, _menuAnchor.dy, 0, 0),
          Offset.zero & size,
        ),
        color: const Color.fromRGBO(30, 30, 38, 1),
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(10),
          side: const BorderSide(color: Color.fromRGBO(124, 92, 255, 0.35)),
        ),
        items: <PopupMenuEntry<String>>[
          _menuItem('open', 'Open', icon: Icons.open_in_new),
          _menuItem('openLocation', 'Open file location',
              icon: Icons.folder_open_outlined),
          const PopupMenuDivider(),
          _menuItem('renameItem', 'Rename', icon: Icons.edit_outlined),
          _menuItem('deleteItem', 'Delete', icon: Icons.delete_outline),
          const PopupMenuDivider(),
          _menuItem('properties', 'Properties',
              icon: Icons.info_outline),
        ],
      );
    } finally {
      _menuOpen = false;
      _diag.event(
          'icon-menu-close', choice == null ? 'dismissed' : 'choice');
      // Same settle as the picket menu: let the exit animation
      // finish before any collapse can clip it.
      _menuSettling = true;
      Timer(const Duration(milliseconds: 320), () {
        _menuSettling = false;
        if (!mounted) return;
        setState(() {});
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted) {
            nativeCall('forceRedraw', const <String, dynamic>{});
          }
        });
        if (!_hover) _scheduleCollapse();
      });
    }
    if (!mounted || choice == null || path.isEmpty) return;
    switch (choice) {
      case 'open':
        _open(path);
      case 'openLocation':
        _send(<String, dynamic>{'type': 'openLocation', 'path': path});
      case 'properties':
        _send(<String, dynamic>{'type': 'properties', 'path': path});
      case 'renameItem':
        await _renameItemDialog(item);
      case 'deleteItem':
        final ok = await _confirmDialog(
            'Move "${asString(item['name'])}" to the Recycle Bin?',
            confirmLabel: 'Delete');
        if (ok && mounted) {
          _send(<String, dynamic>{'type': 'deleteItem', 'path': path});
        }
    }
  }

  Future<void> _renameItemDialog(Json item) async {
    final controller =
        TextEditingController(text: asString(item['name']));
    _menuOpen = true;
    try {
      final name = await showDialog<String>(
        context: context,
        builder: (BuildContext context) {
          return AlertDialog(
            backgroundColor: const Color.fromRGBO(30, 30, 38, 1),
            title: const Text('Rename'),
            content: TextField(
              controller: controller,
              autofocus: true,
              decoration: const InputDecoration(labelText: 'Name'),
              onSubmitted: (String v) => Navigator.of(context).pop(v),
            ),
            actions: <Widget>[
              TextButton(
                onPressed: () => Navigator.of(context).pop(),
                child: const Text('Cancel'),
              ),
              FilledButton(
                style: FilledButton.styleFrom(backgroundColor: kAccent),
                onPressed: () => Navigator.of(context).pop(controller.text),
                child: const Text('Rename'),
              ),
            ],
          );
        },
      );
      if (name != null && name.trim().isNotEmpty) {
        _send(<String, dynamic>{
          'type': 'renameItem',
          'path': asString(item['path']),
          'name': name.trim(),
        });
      }
    } finally {
      _menuOpen = false;
      controller.dispose();
      if (!_hover) _scheduleCollapse();
    }
  }

  Future<bool> _confirmDialog(String message,
      {String confirmLabel = 'Create tab'}) async {
    _menuOpen = true;
    try {
      final ok = await showDialog<bool>(
        context: context,
        builder: (BuildContext context) => AlertDialog(
          backgroundColor: const Color.fromRGBO(30, 30, 38, 1),
          content: Text(message),
          actions: <Widget>[
            TextButton(
              onPressed: () => Navigator.of(context).pop(false),
              child: const Text('Cancel'),
            ),
            FilledButton(
              style: FilledButton.styleFrom(backgroundColor: kAccent),
              onPressed: () => Navigator.of(context).pop(true),
              child: Text(confirmLabel),
            ),
          ],
        ),
      );
      return ok ?? false;
    } finally {
      _menuOpen = false;
      if (!_hover) _scheduleCollapse();
    }
  }

  void _maybePromptCombine() {
    final dst = _state['pendingCombine'];
    if (dst is! String || dst.isEmpty) {
      _combinePromptFor = null;
      return;
    }
    if (_combinePromptFor == dst) return;
    _combinePromptFor = dst;
    unawaited(() async {
      final ok = await _confirmDialog(
          'Combine into "$dst" as a tab?');
      _combinePromptFor = null;
      _send(<String, dynamic>{
        'type': ok ? 'confirmCombine' : 'cancelCombine',
      });
    }());
  }

  Future<void> _renameDialog() async {
    final controller =
        TextEditingController(text: asString(_fence['title']));
    _menuOpen = true;
    try {
      final title = await showDialog<String>(
        context: context,
        builder: (BuildContext context) {
          return AlertDialog(
            backgroundColor: const Color.fromRGBO(30, 30, 38, 1),
            title: const Text('Rename picket'),
            content: TextField(
              controller: controller,
              autofocus: true,
              decoration: const InputDecoration(labelText: 'Title'),
              onSubmitted: (String v) => Navigator.of(context).pop(v),
            ),
            actions: <Widget>[
              TextButton(
                onPressed: () => Navigator.of(context).pop(),
                child: const Text('Cancel'),
              ),
              FilledButton(
                style: FilledButton.styleFrom(backgroundColor: kAccent),
                onPressed: () => Navigator.of(context).pop(controller.text),
                child: const Text('Rename'),
              ),
            ],
          );
        },
      );
      if (title != null && title.trim().isNotEmpty) {
        _send(<String, dynamic>{'type': 'rename', 'title': title.trim()});
      }
    } finally {
      _menuOpen = false;
      controller.dispose();
      if (!_hover) _scheduleCollapse();
    }
  }

  // --- Items ---------------------------------------------------------------

  double get _iconSize =>
      asDouble(_fence['icon_size'], asDouble(_style['icon_size'], 40))
          .clamp(16, 96).toDouble();
  bool get _showTitles => asBool(_style['show_titles'], true);
  bool get _listView => asBool(_fence['list_view'], false);
  double get _cellWidth => _iconSize + 36;
  double get _cellHeight => _iconSize + (_showTitles ? 48 : 14);
  double get _rowHeight => math.max(30.0, _iconSize * 0.75 + 8);

  double _contentHeight(int count, double width) {
    if (count == 0) return 0;
    if (_listView) return 12 + count * _rowHeight;
    final cols = picketCols(width, _cellWidth);
    final rows = (count + cols - 1) ~/ cols;
    return 12 + rows * (_cellHeight + 2) - 2;
  }

  /// Decode every icon up front into ui.Images the painter draws
  /// directly, in small chunks between frames, so rows entering the
  /// viewport mid-scroll never pay file-read + decode on the scroll
  /// frame.
  void _precacheIcons() {
    if (!mounted) return;
    final decode = math.max(1, (_iconSize * _uiScale * _dpr).round());
    final paths = <String>{
      for (final raw in _items)
        if (asString(asJson(raw)['icon']).isNotEmpty)
          asString(asJson(raw)['icon']),
    }.toList();
    final signature = '$decode:${paths.join('|')}';
    if (signature == _precachedIcons) return;
    _precachedIcons = signature;
    // Decode-size change (DPI/icon size): every bitmap is the
    // wrong size, re-decode all. Otherwise only new/changed
    // icon paths decode — one new desktop icon used to
    // re-decode the whole grid. Host icon filenames are
    // content-hashed, so a changed icon is a new path and
    // can never serve stale art from this cache.
    if (decode != _precacheDecode) {
      _precacheDecode = decode;
      for (final image in _iconImages.values) {
        image.dispose();
      }
      _iconImages.clear();
    }
    final wanted = paths.toSet();
    for (final stale in _iconImages.keys
        .where((String k) => !wanted.contains(k)).toList()) {
      _iconImages.remove(stale)?.dispose();
    }
    final missing = paths
        .where((String path) => !_iconImages.containsKey(path))
        .toList();
    IdleCounters.iconReused += paths.length - missing.length;
    if (missing.isEmpty) return;
    unawaited(() async {
      for (var i = 0; i < missing.length; i += 8) {
        if (!mounted || signature != _precachedIcons) return;
        await Future.wait(<Future<void>>[
          for (final path in missing.skip(i).take(8))
            () async {
              try {
                final bytes = await File(path).readAsBytes();
                final codec = await ui.instantiateImageCodec(bytes,
                    targetWidth: decode, targetHeight: decode);
                final frame = await codec.getNextFrame();
                codec.dispose();
                if (!mounted || signature != _precachedIcons) {
                  frame.image.dispose();
                  return;
                }
                IdleCounters.iconDecodes++;
                _iconImages[path]?.dispose();
                _iconImages[path] = frame.image;
                _paintVersion.value++;
              } catch (_) {
                // Missing/corrupt icon: painter draws the fallback.
              }
            }(),
        ]);
        await Future<void>.delayed(const Duration(milliseconds: 8));
      }
    }());
  }

  void _select(String path) {
    _selectedPath = path;
    _focus.requestFocus();
  }

  void _open(String path) =>
      _send(<String, dynamic>{'type': 'open', 'path': path});

  String? _lastTapPath;
  DateTime? _lastTapAt;

  void _itemTapDown(String path) {
    _select(path);
    final now = DateTime.now();
    if (_lastTapPath == path &&
        _lastTapAt != null &&
        now.difference(_lastTapAt!) < const Duration(milliseconds: 400)) {
      _lastTapPath = null;
      _lastTapAt = null;
      _open(path);
    } else {
      _lastTapPath = path;
      _lastTapAt = now;
    }
  }

  int _indexAt(Offset pos, List<Json> items) {
    if (_listView) {
      final i = ((pos.dy - 6 + _offset.value) / _rowHeight).floor();
      return (i >= 0 && i < items.length) ? i : -1;
    }
    final width = _viewportSize.width;
    final cols = picketCols(width, _cellWidth);
    final cw = picketCellW(width, _cellWidth);
    final col = ((pos.dx - 6) / (cw + 2)).floor();
    final row = ((pos.dy - 6 + _offset.value) / (_cellHeight + 2)).floor();
    if (col < 0 || col >= cols || row < 0) return -1;
    final i = row * cols + col;
    return i < items.length ? i : -1;
  }

  double get _thumbHeight => _maxOffset <= 0
      ? _viewportSize.height
      : math.max(
          36.0,
          _viewportSize.height *
              _viewportSize.height /
              (_viewportSize.height + _maxOffset));

  void _scrollbarTo(double dy) {
    final travel = _viewportSize.height - _thumbHeight;
    if (travel <= 0) return;
    _stopChase();
    _offset.value =
        ((dy - _thumbHeight / 2) / travel * _maxOffset)
            .clamp(0.0, _maxOffset)
            .toDouble();
  }

  void _ptrReset() {
    _ptrDown = null;
    _ptrId = null;
    _ptrKind = null;
    _ptrIndex = -1;
    _ptrScrolling = false;
    _ptrDraggingIcon = false;
    _ptrScrollbar = false;
    _velocityTracker = null;
    _dragItem = null;
    _dragPos.value = null;
  }

  void _onItemsDown(PointerDownEvent e, List<Json> items) {
    if (e.buttons == 2) {
      final i = _indexAt(e.localPosition, items);
      _menuAnchor = e.position;
      if (i >= 0) {
        // Icon hit: menu scoped to that icon only.
        _select(asString(items[i]['path']));
        unawaited(_showIconMenu(items[i]));
      } else {
        unawaited(_showMenu());
      }
      return;
    }
    if (e.buttons != 1) return;
    _stopChase();
    _ptrDown = e.localPosition;
    _ptrId = e.pointer;
    _ptrKind = e.kind;
    _ptrStartOffset = _offset.value;
    _velocityTracker = VelocityTracker.withKind(e.kind)
      ..addPosition(e.timeStamp, e.localPosition);
    if (_maxOffset > 0 && e.localPosition.dx > _viewportSize.width - 24) {
      _ptrScrollbar = true;
      _scrollbarTo(e.localPosition.dy);
      return;
    }
    _ptrIndex = _indexAt(e.localPosition, items);
    if (_ptrIndex >= 0) {
      _diag.event(
          'click', 'item="${asString(items[_ptrIndex]['name'])}"');
      _itemTapDown(asString(items[_ptrIndex]['path']));
    }
  }

  void _onItemsMove(PointerMoveEvent e, List<Json> items) {
    if (_ptrDown == null || e.pointer != _ptrId) return;
    _velocityTracker?.addPosition(e.timeStamp, e.localPosition);
    if (_ptrScrollbar) {
      _scrollbarTo(e.localPosition.dy);
      return;
    }
    final delta = e.localPosition - _ptrDown!;
    if (!_ptrScrolling && !_ptrDraggingIcon) {
      final touch = _ptrKind == PointerDeviceKind.touch ||
          _ptrKind == PointerDeviceKind.stylus;
      if (touch) {
        // One-finger swipe up/down scrolls (app-drawer feel),
        // biased vertical so a slightly diagonal swipe still
        // scrolls; only a strongly horizontal drag pulls the
        // icon toward another picket.
        if (delta.distance > 10) {
          if (delta.dy.abs() * 2 >= delta.dx.abs()) {
            _ptrScrolling = true;
            _diag.begin('touch-scroll');
          } else if (_ptrIndex >= 0) {
            _ptrDraggingIcon = true;
          }
        }
      } else if (delta.distance > 6 && _ptrIndex >= 0) {
        _ptrDraggingIcon = true;
      }
    }
    if (_ptrScrolling) {
      _offset.value = (_ptrStartOffset - delta.dy)
          .clamp(0.0, _maxOffset)
          .toDouble();
    } else if (_ptrDraggingIcon && _ptrIndex >= 0) {
      _dragItem = items[_ptrIndex];
      _dragPos.value = e.localPosition;
    }
  }

  void _onItemsUp(PointerUpEvent e, List<Json> items) {
    if (e.pointer != _ptrId) return;
    if (_ptrDraggingIcon && _ptrIndex >= 0) {
      _diag.event('drag-icon-end',
          'item="${asString(items[_ptrIndex]['name'])}"');
      final fenceX = _knownX ?? asDouble(_fence['x'], 0);
      final fenceY = _knownY ?? asDouble(_fence['y'], 0);
      _send(<String, dynamic>{
        'type': 'dropItem',
        'path': asString(items[_ptrIndex]['path']),
        'cursorX': fenceX + e.position.dx,
        'cursorY': fenceY + e.position.dy,
      });
    } else if (_ptrScrolling) {
      _diag.end();
      // Fling: finger velocity carries into the spring.
      final vel =
          _velocityTracker?.getVelocity().pixelsPerSecond.dy ?? 0;
      if (vel.abs() > 60) {
        _chase = WheelChase(
            (_offset.value - vel * 0.35).clamp(0.0, _maxOffset).toDouble())
          ..velocity = (-vel).clamp(-4500.0, 4500.0).toDouble();
        _startChase();
      }
    }
    _ptrReset();
  }

  void _chaseTick(Duration elapsed) {
    if (_chase == null) {
      _stopChase();
      return;
    }
    _chase!.target = _chase!.target.clamp(0.0, _maxOffset).toDouble();
    final last = _lastChaseTick;
    _lastChaseTick = elapsed;
    // First tick after (re)start: assume one 165 Hz frame.
    final dt = last == null
        ? 1 / 165
        : ((elapsed - last).inMicroseconds / 1e6).clamp(1 / 480, 0.05);
    _offset.value = _chase!.step(_offset.value, dt.toDouble());
    if (_chase!.settled) _stopChase();
  }

  void _startChase() {
    _diag.begin('scroll');
    if (_chaseTicker != null && !_chaseTicker!.isActive) {
      _lastChaseTick = null;
      unawaited(_chaseTicker!.start());
    }
  }

  void _stopChase() {
    if (_diag.active && !_ptrScrolling &&
        (_diag._kind == 'scroll' || _diag._kind == 'touch-scroll')) {
      _diag.end();
    }
    _chase = null;
    _lastChaseTick = null;
    _chaseTicker?.stop();
  }

  void _onPointerSignal(PointerSignalEvent event) {
    if (event is! PointerScrollEvent) return;
    // Claim the wheel event. High-res wheels send many small
    // deltas: accumulate them into the target as-is (x1.1 so one
    // notch travels ~1.3 rows like egui/Explorer), never round.
    GestureBinding.instance.pointerSignalResolver.register(event, (e) {
      if (e is! PointerScrollEvent) return;
      final delta = e.scrollDelta.dy * 1.1;
      if (_serverMode) {
        _offset.value =
            (_offset.value + delta).clamp(0.0, _maxOffset).toDouble();
        return;
      }
      final now = DateTime.now().millisecondsSinceEpoch;
      _diag.event('wheel',
          'delta=${delta.toStringAsFixed(1)} gapMs=${_lastWheelMs == 0 ? -1 : now - _lastWheelMs}');
      _lastWheelMs = now;
      if (_chase == null) {
        _chase = WheelChase(_offset.value, omega: 30)
          ..retarget(delta, _maxOffset, feedForward: false);
      } else {
        _chase!.omega = 30;
        _chase!.retarget(delta, _maxOffset, feedForward: false);
      }
      _startChase();
    });
  }

  void _scrollToIndex(int index) {
    double target;
    if (_listView) {
      target = index * _rowHeight;
    } else {
      final cols = picketCols(_viewportSize.width, _cellWidth);
      target = (index ~/ cols) * (_cellHeight + 2);
    }
    target = (target - _cellHeight).clamp(0.0, _maxOffset).toDouble();
    if (_chase == null) {
      _chase = WheelChase(_offset.value);
    }
    _chase!.retarget(target - _chase!.target, _maxOffset);
    _startChase();
  }

  KeyEventResult _onKey(FocusNode node, KeyEvent event) {
    if (event is! KeyDownEvent) return KeyEventResult.ignored;
    // The portal filter field is a descendant; while it has primary focus
    // letters are filter text, not type-ahead.
    if (!_focus.hasPrimaryFocus) return KeyEventResult.ignored;
    final items = _items.map(asJson).toList();
    if (items.isEmpty) return KeyEventResult.ignored;
    final selectedIndex =
        items.indexWhere((Json it) => asString(it['path']) == _selectedPath);
    if (event.logicalKey == LogicalKeyboardKey.enter ||
        event.logicalKey == LogicalKeyboardKey.numpadEnter) {
      if (selectedIndex >= 0) {
        _open(asString(items[selectedIndex]['path']));
        return KeyEventResult.handled;
      }
      return KeyEventResult.ignored;
    }
    final cols =
        _listView ? 1 : picketCols(_viewportSize.width, _cellWidth);
    int? move;
    if (event.logicalKey == LogicalKeyboardKey.arrowRight) move = 1;
    if (event.logicalKey == LogicalKeyboardKey.arrowLeft) move = -1;
    if (event.logicalKey == LogicalKeyboardKey.arrowDown) move = cols;
    if (event.logicalKey == LogicalKeyboardKey.arrowUp) move = -cols;
    if (move != null) {
      final next = selectedIndex < 0
          ? 0
          : (selectedIndex + move).clamp(0, items.length - 1).toInt();
      _select(asString(items[next]['path']));
      _scrollToIndex(next);
      return KeyEventResult.handled;
    }
    // Type-ahead: a letter jumps to the next item starting with it;
    // pressing the same letter again cycles through matches.
    final label = event.logicalKey.keyLabel;
    if (label.length == 1 &&
        label.toLowerCase() != label.toUpperCase()) {
      final letter = label.toLowerCase();
      final matches = <int>[
        for (var i = 0; i < items.length; i++)
          if (asString(items[i]['name']).toLowerCase().startsWith(letter)) i,
      ];
      if (matches.isEmpty) return KeyEventResult.handled;
      final next = matches.firstWhere(
        (int i) => i > selectedIndex,
        orElse: () => matches.first,
      );
      _select(asString(items[next]['path']));
      _scrollToIndex(next);
      return KeyEventResult.handled;
    }
    return KeyEventResult.ignored;
  }

  Widget _itemsView() {
    final items = _items.map(asJson).toList();
    if (items.isEmpty) {
      return const Center(
        child: Text(
          'Drop icons here',
          style: TextStyle(color: Color.fromRGBO(170, 170, 185, 1), fontSize: 12),
        ),
      );
    }
    final hideScrollbars = asBool(_style['hide_scrollbars'], true);
    return LayoutBuilder(
      builder: (BuildContext c, BoxConstraints constraints) {
        _viewportSize = constraints.biggest;
        _gridWidth = constraints.maxWidth - 12;
        _maxOffset = math.max(
            0.0,
            _contentHeight(items.length, constraints.maxWidth) -
                constraints.maxHeight);
        return Listener(
          onPointerSignal: _onPointerSignal,
          onPointerDown: (PointerDownEvent e) => _onItemsDown(e, items),
          onPointerMove: (PointerMoveEvent e) => _onItemsMove(e, items),
          onPointerUp: (PointerUpEvent e) => _onItemsUp(e, items),
          onPointerCancel: (_) => _ptrReset(),
          onPointerHover: (PointerHoverEvent e) {
            final i = _indexAt(e.localPosition, items);
            if (i != _hoverIndex.value) _hoverIndex.value = i;
          },
          child: MouseRegion(
            onExit: (_) => _hoverIndex.value = -1,
            // One layer for the whole grid: scroll frames repaint
            // this surface only, nothing above it.
            child: RepaintBoundary(
              child: CustomPaint(
                size: Size.infinite,
                painter: _ItemsPainter(
                  repaint: Listenable.merge(<Listenable>[
                    _offset,
                    _selected,
                    _hoverIndex,
                    _dragPos,
                    _paintVersion,
                  ]),
                  items: items,
                  offset: _offset,
                  selected: _selected,
                  hoverIndex: _hoverIndex,
                  dragPos: _dragPos,
                  dragItem: () => _dragItem,
                  images: _iconImages,
                  labels: _labelPainters,
                  iconSize: _iconSize,
                  cellWidth: _cellWidth,
                  cellHeight: _cellHeight,
                  rowHeight: _rowHeight,
                  showTitles: _showTitles,
                  listView: _listView,
                  showScrollbar: !hideScrollbars || _hover,
                  maxOffset: _maxOffset,
                ),
              ),
            ),
          ),
        );
      },
    );
  }

  // --- Chrome: titlebar, tabs, portal bar ----------------------------------

  Widget _titlebar(List<int> titlebarTint, double opacity) {
    final title = asString(_fence['title'], 'Picket');
    // Text/icons scale with the global title bar height so a
    // taller bar doesn't leave tiny glyphs floating in it.
    final ts = _titlebarHeight / kTitlebarHeight;
    // Manual pointer handling, not GestureDetector tap-vs-pan: the
    // pan recognizer kept winning the arena, so click-to-pin never
    // fired — pickets only hover-opened and rolled back up the
    // moment the mouse left for the desktop. Here a press that
    // releases within 6 px pins/unpins; moving past 6 px starts
    // the native window drag.
    return Listener(
      behavior: HitTestBehavior.opaque,
      onPointerDown: (PointerDownEvent e) {
        if (e.buttons == 2) {
          _menuAnchor = e.position;
          unawaited(_showMenu());
          return;
        }
        if (e.buttons != 1 || e.localPosition.dx < 40 * ts) return;
        // Bottom strip is the resize zone: never treat a
        // press there as a titlebar move/tap, or dragging a
        // rolled picket down moves it instead of expanding.
        // Even when position-locked: bottom strip is the
        // vertical pull handle (height-only resize).
        if (e.localPosition.dy > _titlebarHeight - 8) return;
        _titleDownPos = e.localPosition;
        _titleDownAt = DateTime.now();
        _titleDragStarted = false;
      },
      onPointerMove: (PointerMoveEvent e) {
        final down = _titleDownPos;
        if (down == null || _titleDragStarted || _locked) return;
        if ((e.localPosition - down).distance > 6) {
          _titleDragStarted = true;
          nativeCall('startDrag');
        }
      },
      onPointerUp: (PointerUpEvent e) {
        final down = _titleDownPos;
        final at = _titleDownAt;
        _titleDownPos = null;
        _titleDownAt = null;
        if (down == null || _titleDragStarted) return;
        if ((e.localPosition - down).distance <= 6 &&
            at != null &&
            DateTime.now().difference(at) <
                const Duration(milliseconds: 500)) {
          _toggleRollup();
        }
      },
      onPointerCancel: (_) {
        _titleDownPos = null;
        _titleDownAt = null;
      },
      child: Container(
        height: _titlebarHeight,
        padding: const EdgeInsets.symmetric(horizontal: 6),
        decoration: BoxDecoration(
          color: rgbColor(titlebarTint, math.min(1.0, opacity * 0.55 + 0.12)),
        ),
        child: Row(
          children: <Widget>[
            // Hamburger: its own tap target so it wins over the titlebar's
            // tap/drag gestures.
            GestureDetector(
              behavior: HitTestBehavior.opaque,
              onTapDown: (TapDownDetails d) {
                _menuAnchor = d.globalPosition;
                unawaited(_showMenu());
              },
              child: Padding(
                padding: EdgeInsets.symmetric(
                    horizontal: 6 * ts, vertical: 7 * ts),
                child: Icon(Icons.menu, size: 18 * ts, color: Colors.white),
              ),
            ),
            Expanded(
              child: Text(
                // The Homestead widget picket's title bar stays
                // blank — cleaner, and the cards name themselves.
                asBool(_fence['widget'], false) ? '' : title,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                textAlign: TextAlign.center,
                style: TextStyle(
                  fontSize: 13 * ts,
                  fontWeight: FontWeight.w600,
                  color: Colors.white,
                ),
              ),
            ),
            // Pin shortcut: tap to keep open / let roll up. Neutral
            // color like the lock beside it; state reads from fill
            // and opacity: pinned is a solid white pin, unpinned a
            // dim outline.
            GestureDetector(
              behavior: HitTestBehavior.opaque,
              onTap: () => _send(<String, dynamic>{'type': 'toggleKeepOpen'}),
              child: Padding(
                padding: EdgeInsets.symmetric(
                    horizontal: 6 * ts, vertical: 7 * ts),
                child: Icon(_keepOpen ? Icons.push_pin : Icons.push_pin_outlined,
                    size: 16 * ts,
                    color: _keepOpen
                        ? Colors.white
                        : const Color.fromRGBO(180, 180, 180, 0.65)),
              ),
            ),
            // Lock shortcut: tap to lock/unlock position. Neutral
            // color either way (the purple accent clashed with some
            // wallpapers); state reads from fill and opacity instead:
            // locked is a solid white lock, unlocked a dim outline.
            GestureDetector(
              behavior: HitTestBehavior.opaque,
              onTap: () => _send(<String, dynamic>{'type': 'toggleLock'}),
              child: Padding(
                padding: EdgeInsets.symmetric(
                    horizontal: 6 * ts, vertical: 7 * ts),
                child: Icon(_locked ? Icons.lock : Icons.lock_open_outlined,
                    size: 16 * ts,
                    color: _locked
                        ? Colors.white
                        : const Color.fromRGBO(180, 180, 180, 0.65)),
              ),
            ),
            SizedBox(
              width: 22 * ts,
              child: _rolled
                  ? Icon(Icons.expand_more,
                      size: 16 * ts,
                      color: const Color.fromRGBO(190, 190, 205, 1))
                  : null,
            ),
          ],
        ),
      ),
    );
  }

  Widget _tabsRow() {
    final tabs = asList(_fence['tabs']).map(asJson).toList();
    final active = asInt(_fence['active_tab'], 0);
    final mouseover = asBool(_style['tabs_mouseover'], false);
    return Container(
      height: 27,
      padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 3),
      child: Row(
        children: <Widget>[
          for (var i = 0; i < tabs.length; i++)
            Expanded(
              child: MouseRegion(
                onEnter: (_) {
                  if (mouseover && i != active) {
                    _send(<String, dynamic>{'type': 'setTab', 'tab': i});
                  }
                },
                child: GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  onTap: () {
                    if (HardwareKeyboard.instance.isShiftPressed) {
                      _send(<String, dynamic>{
                        'type': 'detachTab',
                        'tab': i,
                      });
                    } else if (i != active) {
                      _send(<String, dynamic>{'type': 'setTab', 'tab': i});
                    }
                  },
                  child: Container(
                    margin: const EdgeInsets.symmetric(horizontal: 2),
                    alignment: Alignment.center,
                    decoration: BoxDecoration(
                      color: i == active
                          ? kAccent.withValues(alpha: 0.45)
                          : Colors.white.withValues(alpha: 0.06),
                      borderRadius: BorderRadius.circular(6),
                      border: i == active
                          ? Border.all(color: kAccent.withValues(alpha: 0.8))
                          : null,
                    ),
                    child: Text(
                      asString(tabs[i]['title'], 'Tab ${i + 1}'),
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontSize: 11,
                        color: i == active
                            ? Colors.white
                            : const Color.fromRGBO(190, 190, 205, 1),
                      ),
                    ),
                  ),
                ),
              ),
            ),
        ],
      ),
    );
  }

  String _parentDir(String dir) {
    var d = dir.replaceAll('/', r'\');
    while (d.length > 3 && d.endsWith(r'\')) {
      d = d.substring(0, d.length - 1);
    }
    final idx = d.lastIndexOf(r'\');
    if (idx < 0) return dir;
    if (idx == 2 && d.length >= 3 && d[1] == ':') return d.substring(0, 3);
    if (idx == 0) return r'\';
    return d.substring(0, idx);
  }

  /// Homestead widget picket: weather, thermostat, car, cameras
  /// and other devices (no lighting/plugs/scenes), fed by the
  /// local Homestead app through the host. Offline when absent.
  Widget _homesteadView() {
    final data = _state['homestead'];
    Widget line(String text,
            {bool bold = false, double size = 14, Color color = Colors.white}) =>
        Padding(
          padding: const EdgeInsets.symmetric(vertical: 2),
          child: Text(text,
              style: TextStyle(
                  color: color,
                  fontSize: size,
                  fontWeight: bold ? FontWeight.w700 : FontWeight.w400)),
        );
    // Homestead design language: #151A24 cards on #0B0E14, indigo accent.
    Widget section(String title, List<Widget> rows) => Container(
          margin: const EdgeInsets.only(bottom: 12),
          padding: const EdgeInsets.fromLTRB(14, 12, 14, 12),
          decoration: BoxDecoration(
            color: const Color(0xFF151A24).withValues(alpha: 0.92),
            borderRadius: BorderRadius.circular(12),
            border: Border.all(color: const Color(0xFF6366F1).withValues(alpha: 0.25)),
          ),
          child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                line(title.toUpperCase(), bold: true, size: 12),
                ...rows,
              ]),
        );
    String fmtNum(Object? v, [int digits = 0]) => v is num
        ? v.toStringAsFixed(digits)
        : '—';
    if (data is! Map) {
      return Center(
        child: Padding(
          padding: const EdgeInsets.all(20),
          child: line(
              _serverMode
                  ? 'Paused in Server mode.\n'
                      'Turn Server mode off in the tray to resume.'
                  : 'Homestead is not running on this PC.\n'
                      'Start it and this widget fills in.',
              size: 14),
        ),
      );
    }
    final d = asJson(data);
    final rows = <Widget>[
      // Staleness vs system time: renders nothing while the
      // snapshot is fresh, a badge when it ages out.
      _FeedStaleBanner(
          generatedAtMs: d['generated_at_ms'] is num
              ? (d['generated_at_ms'] as num).toInt()
              : null),
    ];
    final weather = d['weather'];
    if (weather is Map) {
      final w = asJson(weather);
      final code = w['code'] is num ? (w['code'] as num).toInt() : -1;
      final hourly = asList(w['hourly']).map(asJson).toList();
      String hourLabel(Object? time) {
        // Snapshot times are local ISO ("2026-12-19T15:00").
        final h = int.tryParse(
                asString(time).split('T').last.split(':').first) ??
            0;
        final h12 = h % 12 == 0 ? 12 : h % 12;
        return '$h12 ${h < 12 ? 'AM' : 'PM'}';
      }
      rows.add(section('Weather', <Widget>[
        // Same layout as full Homestead's tile: condition icon
        // beside the temperature, label under it, hourly strip.
        Row(crossAxisAlignment: CrossAxisAlignment.center, children: <Widget>[
          _WeatherIcon(code: code, isDay: w['is_day'] != false),
          const SizedBox(width: 10),
          Expanded(child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                line('${fmtNum(w['temp_f'])}°F  feels ${fmtNum(w['feels_f'])}°F',
                    bold: true, size: 20),
                if (asString(w['condition']).isNotEmpty)
                  line(asString(w['condition']), size: 13),
              ])),
        ]),
        line('${asString(w['place'])} · H ${fmtNum(w['high_f'])}° '
            'L ${fmtNum(w['low_f'])}° · humidity ${fmtNum(w['humidity'])}% · '
            'wind ${fmtNum(w['wind_mph'])} mph'),
        if (hourly.isNotEmpty) ...<Widget>[
          const SizedBox(height: 6),
          line('Hourly', size: 12),
          Row(children: <Widget>[
            for (final h in hourly.take(6))
              Expanded(child: Column(children: <Widget>[
                line(hourLabel(h['time']), size: 11),
                _WeatherIcon(
                    code: h['code'] is num ? (h['code'] as num).toInt() : -1,
                    isDay: h['is_day'] != false, size: 26),
                line('${fmtNum(h['temp_f'])}°', bold: true, size: 12),
              ])),
          ]),
        ],
      ]));
    }
    final thermo = d['thermostat'];
    if (thermo is Map) {
      final t = asJson(thermo);
      final target = t['heat_setpoint_f'] ?? t['cool_setpoint_f'] ??
          t['target_f'];
      rows.add(section('Thermostat', <Widget>[
        line('${fmtNum(t['temp_f'], 1)}°F inside'
            '${target != null ? ' · set ${fmtNum(target)}°F' : ''}',
            bold: true, size: 18),
        line('${asString(t['name'], 'Thermostat')}'
            '${t['humidity'] != null ? ' · humidity ${fmtNum(t['humidity'])}%' : ''}'
            '${t['operation'] != null ? ' · ${t['operation']}' : ''}'),
        // Same gauge as full Homestead: 40-100F gradient segments,
        // setpoint marker tick.
        _TempGauge(value: (t['temp_f'] as num?)?.toDouble() ?? 0,
            min: 40, max: 100,
            marker: target is num ? target.toDouble() : null),
      ]));
    }
    final car = d['car'];
    if (car is Map) {
      final c = asJson(car);
      final updatedMs = c['updated_at_ms'] is num
          ? (c['updated_at_ms'] as num).toInt() : null;
      final fetchedMs = c['fetched_at_ms'] is num
          ? (c['fetched_at_ms'] as num).toInt() : null;
      final now = DateTime.now();
      final stale = carDataStale(updatedMs, now);
      final asOf = carAsOfPrefix(updatedMs, now);
      final dim = stale ? const Color(0xFF8B94A7) : Colors.white;
      final flags = <String>[
        if (c['engine_on'] == true) 'engine on'
        else if (stale && c['engine_on'] == false) 'engine off',
        if (c['armed'] == true) 'locked'
        else if (c['armed'] == false) 'UNLOCKED',
        if (c['door_open'] == true) 'door open',
        if (c['trunk_open'] == true) 'trunk open',
        if (c['hood_open'] == true) 'hood open',
        if (c['low_battery'] == true) 'LOW BATTERY',
      ];
      rows.add(section('Car', <Widget>[
        line('${asString(c['name'], 'Car')} · '
            '${fmtNum(c['battery_voltage'], 1)}V',
            bold: true, size: 18, color: dim),
        line(carDataLabel(updatedMs, fetchedMs, now),
            bold: stale, size: 12,
            color: stale ? const Color(0xFFF97316) : const Color(0xFF8B94A7)),
        if (flags.isNotEmpty)
          line('$asOf${flags.join(' · ')}', color: dim),
        _VoltageGauge(
            voltage: (c['battery_voltage'] as num?)?.toDouble() ?? 0,
            stale: stale),
        if (c['cabin_temp_f'] != null) ...<Widget>[
          line('Cabin ${fmtNum(c['cabin_temp_f'])}°F', color: dim),
          _TempGauge(value: (c['cabin_temp_f'] as num).toDouble(),
              min: 0, max: 120, stale: stale),
        ],
      ]));
    }
    final cameras = asList(d['cameras']);
    if (cameras.isNotEmpty) {
      // Frame rate AND quality are Homestead's own per-camera
      // settings, read from its snapshot and written back to it:
      // change either app and the other follows immediately.
      rows.add(section('Cameras', <Widget>[
        for (final camRaw in cameras) ...<Widget>[
          Builder(builder: (context) {
            final cam = asJson(camRaw);
            final fpsMode = asString(cam['fps_mode'], 'low');
            final template = asString(cam['template']);
            // Segmented control matching Homestead: fixed label
            // column, equal segments in one track, one height.
            Widget segRow(String label, List<List<String>> opts,
                String current, String key) => Padding(
                  padding: const EdgeInsets.only(top: 6),
                  child: Row(children: <Widget>[
                    SizedBox(width: 72, child: line(label, size: 12)),
                    Expanded(child: Container(
                      padding: const EdgeInsets.all(2),
                      decoration: BoxDecoration(
                          color: const Color(0xFF2A3245),
                          borderRadius: BorderRadius.circular(8)),
                      child: Row(children: <Widget>[
                        for (final o in opts)
                          Expanded(child: GestureDetector(
                            onTap: () { if (current != o[0]) {
                              _send(<String, dynamic>{'type': 'setCameraSetting',
                                'id': asString(cam['id']), key: o[0]}); } },
                            child: Container(
                              height: 24, alignment: Alignment.center,
                              decoration: BoxDecoration(
                                  color: current == o[0]
                                      ? const Color(0xFF6366F1)
                                      : Colors.transparent,
                                  borderRadius: BorderRadius.circular(6)),
                              child: Text(o[1], style: TextStyle(
                                  fontSize: 12,
                                  color: current == o[0]
                                      ? Colors.white : Colors.white70)),
                            ),
                          )),
                      ]),
                    )),
                  ]),
                );
            return Column(crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                line('📷 ${asString(cam['name'])}', bold: true, size: 14),
                if (template == 'tapo1' || template == 'tapo2')
                  segRow('Quality', const <List<String>>[
                      ['tapo1', 'Stream 1 · HD'], ['tapo2', 'Stream 2 · SD']],
                      template, 'template'),
                segRow('Frame rate', const <List<String>>[
                    ['low', '12 fps'], ['native', 'Native']],
                    fpsMode, 'fps_mode'),
                _CameraPreview(name: asString(cam['name']),
                    cameraId: asString(cam['id']),
                    fpsMode: fpsMode,
                    initialPng: asString(cam['frame_png']),
                    displayScale: _uiScale,
                    onDiag: (String e) =>
                        _diag.event(e, IdleCounters.line)),
              ]);
          }),
        ],
      ]));
    }
    final devices = asList(d['devices']);
    if (devices.isNotEmpty) {
      rows.add(section('Devices', <Widget>[
        for (final dev in devices)
          line('${asJson(dev)['online'] == true ? '●' : '○'} '
              '${asString(asJson(dev)['name'])}'
              '${asJson(dev)['state'] == true ? ' · on' : ''}'),
      ]));
    }
    if (rows.isEmpty) {
      rows.add(line('Homestead is running, but no widget data yet.'));
    }
    return ListView(
      padding: const EdgeInsets.fromLTRB(16, 12, 16, 16),
      children: rows,
    );
  }

  Widget _portalBar(Json portal) {
    final root = asString(portal['root']);
    final dir = asString(portal['dir'], root);
    final atRoot = dir.toLowerCase() == root.toLowerCase();
    return Container(
      height: 36,
      padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 4),
      child: Row(
        children: <Widget>[
          IconButton(
            icon: const Icon(Icons.arrow_back, size: 16),
            color: Colors.white,
            disabledColor: Colors.white24,
            tooltip: 'Back',
            padding: EdgeInsets.zero,
            constraints: const BoxConstraints.tightFor(width: 28, height: 28),
            onPressed: atRoot
                ? null
                : () => _send(<String, dynamic>{
                      'type': 'portalNav',
                      'dir': _parentDir(dir),
                    }),
          ),
          Expanded(
            child: TextField(
              controller: _filter,
              style: const TextStyle(fontSize: 12, color: Colors.white),
              decoration: InputDecoration(
                hintText: 'Filter…',
                hintStyle: const TextStyle(
                  fontSize: 12,
                  color: Color.fromRGBO(150, 150, 165, 1),
                ),
                isDense: true,
                contentPadding:
                    const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
                filled: true,
                fillColor: Colors.white.withValues(alpha: 0.07),
                border: OutlineInputBorder(
                  borderRadius: BorderRadius.circular(6),
                  borderSide: BorderSide.none,
                ),
              ),
              onChanged: (String v) {
                _filterTimer?.cancel();
                _filterTimer = Timer(const Duration(milliseconds: 300), () {
                  _send(<String, dynamic>{
                    'type': 'portalFilter',
                    'filter': v,
                  });
                });
              },
            ),
          ),
          IconButton(
            icon: const Icon(Icons.folder_open_outlined, size: 16),
            color: Colors.white,
            tooltip: 'Open folder',
            padding: EdgeInsets.zero,
            constraints: const BoxConstraints.tightFor(width: 28, height: 28),
            onPressed: () => _open(dir),
          ),
        ],
      ),
    );
  }

  // --- Resize zones + snap glow ---------------------------------------------

  Widget _resizeZone(String edge, MouseCursor cursor,
      {double? left, double? right, double? top, double? bottom,
      double? width, double? height}) {
    return Positioned(
      left: left,
      right: right,
      top: top,
      bottom: bottom,
      width: width,
      height: height,
      child: MouseRegion(
        cursor: cursor,
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          // Start on press, not pan-start: pan slop (~18px)
          // lost the race to the titlebar's manual drag (6px)
          // on a rolled picket's bottom edge and to the icon
          // grid's scroll recognizer when expanded, so
          // drag-down-to-expand silently did nothing.
          onPanDown: (DragDownDetails d) {
            _resizing = true;
            _collapseTimer?.cancel();
            _diag.event('resize-start', 'edge=$edge');
            nativeCall(
              'startResize',
              <String, dynamic>{'edge': edge},
            );
          },
          onPanCancel: () => _resizing = false,
        ),
      ),
    );
  }

  List<Widget> _resizeZones() {
    const e = 8.0; // edge thickness
    const c = 16.0; // corner size
    // Position lock pins x/y/width, but the bottom pull
    // handle stays live: height-only resize must work on a
    // locked picket (main PC bars are locked; server's
    // aren't, which hid the handle there only).
    if (_locked) {
      return <Widget>[
        _resizeZone('bottom', SystemMouseCursors.resizeUpDown,
            bottom: 0, left: c, right: c, height: e),
      ];
    }
    return <Widget>[
      _resizeZone('left', SystemMouseCursors.resizeLeftRight,
          left: 0, top: c, bottom: c, width: e),
      _resizeZone('right', SystemMouseCursors.resizeLeftRight,
          right: 0, top: c, bottom: c, width: e),
      _resizeZone('top', SystemMouseCursors.resizeUpDown,
          top: 0, left: c, right: c, height: e),
      _resizeZone('bottom', SystemMouseCursors.resizeUpDown,
          bottom: 0, left: c, right: c, height: e),
      _resizeZone('topleft', SystemMouseCursors.resizeUpLeftDownRight,
          left: 0, top: 0, width: c, height: c),
      _resizeZone('topright', SystemMouseCursors.resizeUpRightDownLeft,
          right: 0, top: 0, width: c, height: c),
      _resizeZone('bottomleft', SystemMouseCursors.resizeUpRightDownLeft,
          left: 0, bottom: 0, width: c, height: c),
      _resizeZone('bottomright', SystemMouseCursors.resizeUpLeftDownRight,
          right: 0, bottom: 0, width: c, height: c),
    ];
  }

  List<Widget> _glowEdges(int sides, double alpha) {
    if (sides == 0 || alpha <= 0) return const <Widget>[];
    final color =
        kAccent.withValues(alpha: alpha.clamp(0.0, 1.0).toDouble());
    final shadow = <BoxShadow>[
      BoxShadow(color: kAccent.withValues(alpha: 0.8 * alpha), blurRadius: 10),
    ];
    Widget edge({double? l, double? r, double? t, double? b,
        double? w, double? h}) {
      return Positioned(
        left: l,
        right: r,
        top: t,
        bottom: b,
        width: w,
        height: h,
        child: IgnorePointer(
          child: Container(
            decoration: BoxDecoration(color: color, boxShadow: shadow),
          ),
        ),
      );
    }

    return <Widget>[
      if (sides & 1 != 0) edge(l: 0, t: 0, b: 0, w: 3),
      if (sides & 2 != 0) edge(t: 0, l: 0, r: 0, h: 3),
      if (sides & 4 != 0) edge(r: 0, t: 0, b: 0, w: 3),
      if (sides & 8 != 0) edge(b: 0, l: 0, r: 0, h: 3),
    ];
  }

  /// Fade-until-mouseover wrapper, only in the tree when enabled:
  /// an always-present AnimatedOpacity is a full-window layer.
  Widget _maybeFade(bool fade, Widget child) {
    if (!fade) return child;
    return AnimatedOpacity(
      opacity: _hover ? 1 : 0.35,
      duration: const Duration(milliseconds: 200),
      child: child,
    );
  }

  @override
  Widget build(BuildContext context) {
    if (widget.state == null) {
      // Waiting for the host's first state.
      return const Scaffold(
        backgroundColor: Colors.transparent,
        body: SizedBox.expand(),
      );
    }
    if (!asBool(_state['visible'], true)) {
      return const Scaffold(
        backgroundColor: Colors.transparent,
        body: SizedBox.expand(),
      );
    }
    final style = _style;
    final opacity = asDouble(_fence['opacity'], asDouble(style['opacity'], 1.0))
        .clamp(0.05, 1.0).toDouble();
    final tint = _fence['tint'] is List
        ? asRgb(_fence['tint'], const [0, 0, 0])
        : asRgb(style['tint'], const [0, 0, 0]);
    final titlebarTint = asRgb(style['titlebar_tint'], const [0, 0, 0]);
    final radius = asDouble(style['corner_radius'], 8).clamp(0, 32).toDouble();
    final tabs = asList(_fence['tabs']);
    final portal = _portal;
    final fade = asBool(style['fade_until_mouseover'], false);
    _diag.enabled = asBool(style['diagnostics_enabled'], true);
    _syncZOrder();
    _scheduleVisibilityReport();

    // Icon grid pre-rendered even while rolled (clipped by the
    // titlebar window/region): opening never pays grid build +
    // first paint. The Homestead view stays gated so its
    // camera poll only runs while open.
    final content = Column(
      children: <Widget>[
        _titlebar(titlebarTint, opacity),
        if (tabs.length > 1) _tabsRow(),
        if (portal != null) _portalBar(portal),
        Expanded(child: asBool(_fence['widget'], false)
            ? (_displayExpanded
                ? _homesteadView()
                : const SizedBox.expand())
            : _itemsView()),
      ],
    );

    return Scaffold(
      backgroundColor: Colors.transparent,
      body: Focus(
        focusNode: _focus,
        autofocus: true,
        onKeyEvent: _onKey,
        child: MouseRegion(
          onEnter: (_) => _onHoverEnter(),
          onExit: (_) => _onHoverExit(),
          child: GestureDetector(
            behavior: HitTestBehavior.deferToChild,
            onSecondaryTapDown: (TapDownDetails d) {
              // Body right-click opens the same menu (titlebar/items handle
              // their own and win the arena first).
              _menuAnchor = d.globalPosition;
              unawaited(_showMenu());
            },
            child: _maybeFade(
              // No separate fade stage while opening/closing:
              // the whole picket animates as one unit.
              fade && !_revealAnimating,
              Stack(
                fit: StackFit.expand,
                children: <Widget>[
                  // Whole UI scales with resolution: layout at
                  // window/uiScale, painted scaled to fill, so
                  // title bar, text, icons and widgets keep
                  // their screen fraction at any resolution.
                  LayoutBuilder(
                    builder: (context, cons) => Transform.scale(
                      scale: _renderScale,
                      alignment: Alignment.topLeft,
                      child: SizedBox(
                        width: cons.maxWidth / _renderScale,
                        height: cons.maxHeight / _renderScale,
                        child: Container(
                          decoration: BoxDecoration(
                            // Frosted black: near-black tint over
                            // the native acrylic backdrop.
                            color: rgbColor(tint, opacity * 0.55),
                            borderRadius:
                                BorderRadius.circular(radius),
                            border: Border.all(
                              color: Colors.white
                                  .withValues(alpha: 0.09),
                            ),
                          ),
                          // No ClipRRect: full-window saveLayer.
                          // Content lays out at full height even
                          // while titlebar-sized (surface clips
                          // it), so expanding needs no relayout
                          // stage mid-animation.
                          child: OverflowBox(
                            alignment: Alignment.topCenter,
                            minHeight: 0,
                            maxHeight: math.max(
                                cons.maxHeight / _renderScale,
                                _fullHeight / _viewDpr / _renderScale),
                            child: SizedBox(
                              height: math.max(
                                  cons.maxHeight / _renderScale,
                                  _fullHeight / _viewDpr / _renderScale),
                              // Grid raster isolated from
                              // titlebar/scrollbar repaints.
                              child: RepaintBoundary(child: content),
                            ),
                          ),
                        ),
                      ),
                    ),
                  ),
                  ..._glowEdges(_snapSides, 0.95),
                  ..._glowEdges(_settleSides, _settleOpacity),
                  ..._resizeZones(),
                  // Visible pull handle on hover so the
                  // bottom resize affordance is discoverable.
                  if (_hover)
                    Positioned(
                      bottom: 2,
                      left: 0,
                      right: 0,
                      child: IgnorePointer(
                        child: Center(
                          child: Container(
                            width: 44,
                            height: 4,
                            decoration: BoxDecoration(
                              color: Colors.white
                                  .withValues(alpha: 0.45),
                              borderRadius:
                                  BorderRadius.circular(2),
                            ),
                          ),
                        ),
                      ),
                    ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}


/// Weather condition icon, painter-drawn to match full
/// Homestead's tile exactly (same shapes/colours, no emoji):
/// sun/moon crescent, cloud, fog, drizzle/rain, snow, storm.
/// [code] is the Open-Meteo WMO weather code from the snapshot;
/// older Homestead builds send no code, which reads as cloudy.
class _WeatherIcon extends StatelessWidget {
  const _WeatherIcon({required this.code, required this.isDay,
      this.size = 52});
  final int code; final bool isDay; final double size;
  @override Widget build(BuildContext context) => SizedBox(
      width: size, height: size,
      child: CustomPaint(painter: _WeatherIconPainter(code, isDay)));
}

class _WeatherIconPainter extends CustomPainter {
  _WeatherIconPainter(this.code, this.isDay);
  final int code; final bool isDay;

  // Same condition buckets as Homestead's weather.rs.
  String get _cond => switch (code) {
        0 => 'clear',
        1 || 2 => 'partly',
        45 || 48 => 'fog',
        51 || 53 || 55 || 56 || 57 => 'drizzle',
        61 || 63 || 65 || 66 || 67 || 80 || 81 || 82 => 'rain',
        71 || 73 || 75 || 77 || 85 || 86 => 'snow',
        95 || 96 || 99 => 'storm',
        _ => 'cloudy',
      };

  @override
  void paint(Canvas canvas, Size size) {
    const sun = Color(0xFFF5B821);
    const cloud = Color(0xFF9AA7BD);
    const cloudDark = Color(0xFF6B788F);
    const rain = Color(0xFF38BDF8);
    final u = size.width / 52.0;
    final c = Offset(size.width / 2, size.height / 2);
    Paint fill(Color col) => Paint()..color = col;
    Paint stroke(Color col, double w) => Paint()
      ..color = col
      ..strokeWidth = w * u
      ..strokeCap = StrokeCap.round;

    void drawSun(Offset center, double r) {
      if (isDay) {
        for (var i = 0; i < 8; i++) {
          final a = i * math.pi / 4;
          final dir = Offset(math.cos(a), math.sin(a));
          canvas.drawLine(center + dir * (r + 2.5 * u),
              center + dir * (r + 6.5 * u), stroke(sun, 2.2));
        }
        canvas.drawCircle(center, r, fill(sun));
      } else {
        // Crescent moon: filled path, outer arc closed by an
        // inner arc from an offset centre (Homestead's shape).
        final tip = 72.0 * math.pi / 180;
        final innerC = center + Offset(r * 0.42, 0);
        final innerR = r * 0.957;
        final start = math.atan2(math.sin(tip), math.cos(tip) - 0.42);
        final path = Path();
        for (var i = 0; i <= 32; i++) {
          final t = i / 32;
          final ao = -tip - t * (2 * math.pi - 2 * tip);
          final p = center + Offset(math.cos(ao) * r, math.sin(ao) * r);
          if (i == 0) { path.moveTo(p.dx, p.dy); } else { path.lineTo(p.dx, p.dy); }
        }
        for (var i = 32; i >= 0; i--) {
          final t = i / 32;
          final ai = -start - t * (2 * math.pi - 2 * start);
          final p = innerC + Offset(math.cos(ai) * innerR, math.sin(ai) * innerR);
          path.lineTo(p.dx, p.dy);
        }
        path.close();
        canvas.drawPath(path, fill(sun));
      }
    }

    void drawCloud(Offset center, double w, Color col) {
      final h = w * 0.52;
      canvas.drawCircle(center + Offset(-w * 0.24, h * 0.12), h * 0.52, fill(col));
      canvas.drawCircle(center + Offset(w * 0.05, -h * 0.22), h * 0.68, fill(col));
      canvas.drawCircle(center + Offset(w * 0.30, h * 0.14), h * 0.46, fill(col));
      canvas.drawRRect(
          RRect.fromRectAndRadius(
              Rect.fromLTRB(center.dx - w * 0.48, center.dy + h * 0.05,
                  center.dx + w * 0.48, center.dy + h * 0.48),
              Radius.circular(h * 0.3)),
          fill(col));
    }

    switch (_cond) {
      case 'clear':
        drawSun(c, 13 * u);
      case 'partly':
        drawSun(c + Offset(-9 * u, -9 * u), 8 * u);
        drawCloud(c + Offset(4 * u, 8 * u), 34 * u, cloud);
      case 'fog':
        drawCloud(c + Offset(0, -8 * u), 36 * u, cloud);
        for (var i = 0; i < 3; i++) {
          final y = c.dy + (8 + i * 7) * u;
          canvas.drawLine(Offset(c.dx - 15 * u, y),
              Offset(c.dx + 15 * u, y), stroke(cloudDark, 2.4));
        }
      case 'drizzle' || 'rain':
        drawCloud(c + Offset(0, -9 * u), 38 * u, cloudDark);
        final drops = _cond == 'drizzle' ? 3 : 4;
        for (var i = 0; i < drops; i++) {
          final x = c.dx + (-13.5 + i * 9) * u;
          canvas.drawLine(Offset(x, c.dy + 9 * u),
              Offset(x - 3 * u, c.dy + 19 * u), stroke(rain, 2.4));
        }
      case 'snow':
        drawCloud(c + Offset(0, -9 * u), 38 * u, cloud);
        for (var i = 0; i < 3; i++) {
          final center = Offset(c.dx + (-12 + i * 12) * u, c.dy + 14 * u);
          for (var k = 0; k < 3; k++) {
            final a = k * math.pi / 3;
            final dir = Offset(math.cos(a), math.sin(a)) * 4.5 * u;
            canvas.drawLine(center - dir, center + dir, stroke(rain, 1.8));
          }
        }
      case 'storm':
        drawCloud(c + Offset(0, -10 * u), 40 * u, cloudDark);
        final bolt = Path()
          ..moveTo(c.dx + 3 * u, c.dy + 4 * u)
          ..lineTo(c.dx - 5 * u, c.dy + 15 * u)
          ..lineTo(c.dx + 0.5 * u, c.dy + 15 * u)
          ..lineTo(c.dx - 3 * u, c.dy + 24 * u)
          ..lineTo(c.dx + 7 * u, c.dy + 11 * u)
          ..lineTo(c.dx + 1.5 * u, c.dy + 11 * u)
          ..close();
        canvas.drawPath(bolt, fill(sun));
      default: // cloudy
        drawCloud(c, 40 * u, cloud);
    }
  }

  @override
  bool shouldRepaint(_WeatherIconPainter old) =>
      old.code != code || old.isDay != isDay;
}

/// Homestead gauges, identical mapping/colours to the full app:
/// 14 rounded segments, gap 3, track #2A3245.
const Color _gaugeTrack = Color(0xFF2A3245);

Widget _gaugeRow(int lit, Color Function(int) litColor, {double? markerFrac}) {
  return Padding(padding: const EdgeInsets.symmetric(vertical: 4),
    child: LayoutBuilder(builder: (context, cons) {
      final w = cons.maxWidth;
      return Stack(children: <Widget>[
        Row(children: <Widget>[
          for (var i = 0; i < 14; i++)
            Expanded(child: Container(height: 20,
              margin: EdgeInsets.only(right: i == 13 ? 0 : 3),
              decoration: BoxDecoration(
                color: i < lit ? litColor(i) : _gaugeTrack,
                borderRadius: BorderRadius.circular(2)))),
        ]),
        if (markerFrac != null)
          Positioned(left: (markerFrac.clamp(0.0, 1.0) * w) - 1,
            top: 0, bottom: 0,
            child: Container(width: 2, color: const Color(0xFFE7EBF2))),
      ]);
    }));
}

/// Voltage: fill curve 11.0V empty -> 12.7V full (pow 1.6),
/// zones red <=11.6, orange <12.0, green >=12.0 (Homestead/drone.rs).
Color _staleColor(Color c) {
  final grey = (c.r + c.g + c.b) / 3;
  double m(double v) => ((v + grey * 2) / 3) / 2 + 0.125;
  return Color.from(alpha: 1, red: m(c.r), green: m(c.g), blue: m(c.b));
}

class _VoltageGauge extends StatelessWidget {
  const _VoltageGauge({required this.voltage, this.stale = false});
  final double voltage;
  final bool stale;
  @override Widget build(BuildContext context) {
    final frac = ((voltage - 11.0) / 1.7).clamp(0.0, 1.0);
    final lit = (math.pow(frac, 1.6) * 14).round().clamp(0, 14);
    final color = voltage <= 11.6 ? const Color(0xFFF43F5E)
        : voltage < 12.0 ? const Color(0xFFF97316)
        : const Color(0xFF22C55E);
    return _gaugeRow(lit, (_) => stale ? _staleColor(color) : color);
  }
}

/// Temperature: each lit segment coloured by position on
/// Homestead's blue->cyan->green->yellow->orange->red gradient.
Color _tempGradient(double frac) {
  const stops = <List<Object>>[
    [0.0, Color(0xFF2563EB)], [0.25, Color(0xFF06B6D4)],
    [0.5, Color(0xFF22C55E)], [0.7, Color(0xFFEAB308)],
    [0.85, Color(0xFFF97316)], [1.0, Color(0xFFF43F5E)],
  ];
  final f = frac.clamp(0.0, 1.0);
  for (var i = 0; i + 1 < stops.length; i++) {
    final f0 = stops[i][0] as double, f1 = stops[i + 1][0] as double;
    if (f <= f1) {
      return Color.lerp(stops[i][1] as Color, stops[i + 1][1] as Color,
          f1 > f0 ? (f - f0) / (f1 - f0) : 0)!;
    }
  }
  return stops.last[1] as Color;
}

class _TempGauge extends StatelessWidget {
  const _TempGauge({required this.value, required this.min,
      required this.max, this.marker, this.stale = false});
  final double value; final double min; final double max;
  final double? marker;
  final bool stale;
  @override Widget build(BuildContext context) {
    final frac = ((value - min) / (max - min)).clamp(0.0, 1.0);
    final lit = (frac * 14).round().clamp(0, 14);
    return _gaugeRow(lit, (i) => stale ? _staleColor(_tempGradient((i + 0.5) / 14)) : _tempGradient((i + 0.5) / 14),
        markerFrac: marker == null ? null
            : ((marker! - min) / (max - min)).clamp(0.0, 1.0));
  }
}

/// "Stale — last updated …" banner for the Homestead widget,
/// shown only when the snapshot's generated_at_ms is older
/// than kFeedStaleAfter against system time. Own 5 s tick:
/// when the feed wedges no state sends arrive to rebuild us,
/// which is exactly when the badge must appear.
class _FeedStaleBanner extends StatefulWidget {
  const _FeedStaleBanner({required this.generatedAtMs});
  final int? generatedAtMs;
  @override State<_FeedStaleBanner> createState() => _FeedStaleBannerState();
}
class _FeedStaleBannerState extends State<_FeedStaleBanner> {
  Timer? _tick;
  @override void initState() { super.initState();
    _tick = Timer.periodic(const Duration(seconds: 5),
        (_) { if (mounted) setState(() {}); }); }
  @override void dispose() { _tick?.cancel(); super.dispose(); }
  @override Widget build(BuildContext context) {
    final ms = widget.generatedAtMs;
    if (ms == null) return const SizedBox.shrink();
    final stamp = DateTime.fromMillisecondsSinceEpoch(ms);
    if (!isStaleAt(stamp, DateTime.now(), kFeedStaleAfter)) {
      return const SizedBox.shrink();
    }
    return Container(
      margin: const EdgeInsets.only(bottom: 12),
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
      decoration: BoxDecoration(
          color: const Color(0xFF3A2A12).withValues(alpha: 0.92),
          borderRadius: BorderRadius.circular(12),
          border: Border.all(
              color: const Color(0xFFF59E0B).withValues(alpha: 0.5))),
      child: Text(
          'Stale — last updated ${clockLabel(stamp)}. '
          'Waiting for Homestead…',
          style: const TextStyle(color: Color(0xFFFBBF24), fontSize: 13)),
    );
  }
}

/// Mini live camera preview: polls Homestead's binary JPEG
/// frame endpoint (GET /widgets/camera/frame?id=&seq=) at the
/// selected frame rate (12 fps = 83ms, Native = ~30fps fetch;
/// frames change at the camera's own rate). Unchanged frames
/// answer 304 with no body; an old Homestead without the
/// endpoint falls back to the base64 PNG in /widgets.
/// This is Homestead's shared feed — Picket never opens its
/// own RTSP decode — and polling stops outright while the
/// picket is rolled (unmounted), the window is hidden, or
/// Server mode pauses the widget, so Picket never drives
/// Homestead's decoder from off screen. Expanding mounts it
/// and fetches immediately: no stale frame, no first-tick wait.
class _CameraPreview extends StatefulWidget {
  const _CameraPreview({required this.name, this.cameraId = '', required this.fpsMode, required this.initialPng, this.displayScale = 1, this.onDiag});
  final String name; final String cameraId;
  final String fpsMode; final String initialPng;
  final double displayScale;
  final void Function(String event)? onDiag;
  @override State<_CameraPreview> createState() => _CameraPreviewState();
}
class _CameraPreviewState extends State<_CameraPreview>
    with WidgetsBindingObserver {
  // One client for every preview/fetch: keep-alive reuse on
  // the loopback feed instead of a fresh connection (and a
  // force-close) per frame poll.
  static final HttpClient _client = HttpClient()
    ..connectionTimeout = const Duration(seconds: 2)
    ..idleTimeout = const Duration(seconds: 30);
  Timer? _timer; List<int>? _frame; bool _busy = false; int _seq = -1;
  // Staleness vs system time (patched 2026-12-25): when the
  // last NEW frame landed. A fetch hung across hibernate
  // used to wedge _busy forever; the timeout below plus
  // this stamp turn that into a labeled stale badge and a
  // recovered poll instead of last night's frame.
  DateTime? _lastFrameAt;
  bool _staleShown = false;
  // Binary endpoint retry gate: an old Homestead 404s the
  // frame route, so fall back to PNG and re-probe binary
  // every few seconds (Homestead may update under us).
  DateTime _binaryRetryAt = DateTime.fromMillisecondsSinceEpoch(0);
  bool _paused = false;
  Duration get _interval => widget.fpsMode == 'native'
      ? const Duration(milliseconds: 33) : const Duration(milliseconds: 83);
  void _start() {
    _timer?.cancel();
    _timer = Timer.periodic(_interval, (_) => unawaited(_fetch()));
    unawaited(_fetch()); // immediate frame on expand/show
  }
  @override void initState() { super.initState();
    WidgetsBinding.instance.addObserver(this);
    if (widget.initialPng.isNotEmpty) { try { _frame = base64Decode(widget.initialPng); } catch (_) {} }
    _start(); }
  @override void didUpdateWidget(_CameraPreview old) { super.didUpdateWidget(old);
    if (old.fpsMode != widget.fpsMode && !_paused) _start(); }
  @override void didChangeAppLifecycleState(AppLifecycleState state) {
    final hidden = lifecycleHidden(state);
    if (hidden && !_paused) {
      _paused = true;
      _timer?.cancel(); _timer = null;
      IdleCounters.cameraPauses++;
      widget.onDiag?.call('camera-pause-hidden');
    } else if (!hidden && _paused) {
      _paused = false;
      widget.onDiag?.call('camera-resume-visible');
      _start();
    }
  }
  @override void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _timer?.cancel();
    super.dispose();
  }
  Future<void> _fetch() async {
    if (_busy || !mounted || _paused) return; _busy = true;
    IdleCounters.cameraFetches++;
    try {
      // Hard timeout: a connection that died across
      // sleep/hibernate must not hold _busy forever.
      await _fetchInner().timeout(const Duration(seconds: 3));
    } catch (_) { /* Homestead absent/hung: keep last frame */ }
    _busy = false;
    // Surface/clear the stale badge on the poll tick itself;
    // no new frame means no setState from the frame path.
    final stale = _frame != null &&
        isStaleAt(_lastFrameAt, DateTime.now(), kFrameStaleAfter);
    if (mounted && stale != _staleShown) {
      _staleShown = stale;
      if (stale) widget.onDiag?.call('camera-stale-badge');
      setState(() {});
    }
  }
  Future<void> _fetchInner() async {
    if (widget.cameraId.isNotEmpty &&
        !DateTime.now().isBefore(_binaryRetryAt)) {
      if (await _fetchBinary()) return;
      _binaryRetryAt =
          DateTime.now().add(const Duration(seconds: 5));
    }
    await _fetchPngFallback();
  }
  void _noteFrame(List<int> bytes) {
    _lastFrameAt = DateTime.now();
    _staleShown = false;
    if (mounted) setState(() => _frame = bytes);
  }
  /// Binary JPEG endpoint. True when handled (200 new frame
  /// or 304 unchanged); false asks for the PNG fallback.
  Future<bool> _fetchBinary() async {
    final seqPart = _seq >= 0 ? '&seq=$_seq' : '';
    final req = await _client.getUrl(Uri.parse(
        'http://127.0.0.1:18780/widgets/camera/frame'
        '?id=${Uri.encodeQueryComponent(widget.cameraId)}$seqPart'));
    final resp = await req.close();
    if (resp.statusCode == 304) {
      await resp.drain<void>();
      IdleCounters.cameraUnchanged++;
      return true;
    }
    if (resp.statusCode != 200) {
      await resp.drain<void>();
      return false;
    }
    final seq = int.tryParse(
        resp.headers.value('x-frame-seq') ?? '') ?? -1;
    final bytes = await resp.fold<List<int>>(
        <int>[], (a, b) => a..addAll(b));
    if (bytes.isEmpty) return false;
    if (seq >= 0 && seq == _seq) {
      IdleCounters.cameraUnchanged++;
      return true;
    }
    _seq = seq;
    IdleCounters.cameraFrames++;
    _noteFrame(bytes);
    return true;
  }
  /// Old-Homestead path: base64 PNG inside /widgets, matched
  /// by camera id (name as a last resort).
  Future<void> _fetchPngFallback() async {
    final req = await _client.getUrl(Uri.parse('http://127.0.0.1:18780/widgets'));
    final resp = await req.close();
    final text = await resp.transform(utf8.decoder).join();
    final data = asJson(jsonDecode(text));
    for (final cam in asList(data['cameras'])) {
      final c = asJson(cam);
      final mine = widget.cameraId.isNotEmpty
          ? asString(c['id']) == widget.cameraId
          : asString(c['name']) == widget.name;
      if (mine && asString(c['frame_png']).isNotEmpty) {
        final seq = c['frame_seq'] is num ? (c['frame_seq'] as num).toInt() : -1;
        if (seq >= 0 && seq == _seq) {
          IdleCounters.cameraUnchanged++;
          continue;
        }
        _seq = seq;
        final bytes = base64Decode(asString(c['frame_png']));
        IdleCounters.cameraFrames++;
        _noteFrame(bytes);
      }
    }
  }
  @override Widget build(BuildContext context) {
    // Slightly narrower than the card so the camera doesn't
    // dominate the widget; weather/thermostat get the room.
    return Align(
      alignment: Alignment.center,
      child: FractionallySizedBox(
        widthFactor: 1.0,
        child: Container(
      margin: const EdgeInsets.only(top: 6, bottom: 2),
      decoration: BoxDecoration(color: const Color(0xFF0B0E14),
          borderRadius: BorderRadius.circular(8),
          border: Border.all(color: Colors.white.withValues(alpha: 0.09))),
      child: ClipRRect(borderRadius: BorderRadius.circular(8),
        child: AspectRatio(aspectRatio: 16 / 9,
          child: _frame == null
              ? const Center(child: Text('Waiting for camera frame…',
                  style: TextStyle(color: Colors.white54, fontSize: 12)))
              : Stack(fit: StackFit.expand, children: <Widget>[
                  LayoutBuilder(builder: (context, cons) =>
                  Image.memory(Uint8List.fromList(_frame!),
                      fit: BoxFit.contain,
                      // Decode at display size, not camera size:
                      // shown width x uiScale x DPR, so 200%
                      // stays crisp without a native-size bitmap.
                      cacheWidth: math.max(1, (cons.maxWidth *
                              widget.displayScale *
                              MediaQuery.devicePixelRatioOf(context))
                          .round()),
                      gaplessPlayback: true,
                      filterQuality: FilterQuality.medium)),
                  if (_staleShown && _lastFrameAt != null)
                    Positioned(left: 8, bottom: 8,
                      child: Container(
                        padding: const EdgeInsets.symmetric(
                            horizontal: 8, vertical: 4),
                        decoration: BoxDecoration(
                            color: Colors.black.withValues(alpha: 0.72),
                            borderRadius: BorderRadius.circular(6),
                            border: Border.all(color: const Color(0xFFF59E0B)
                                .withValues(alpha: 0.6))),
                        child: Text(
                            'Stale — last frame '
                            '${clockLabel(_lastFrameAt!, seconds: true)}',
                            style: const TextStyle(
                                color: Color(0xFFFBBF24), fontSize: 11)),
                      )),
                ])),
        ),
      ),
      ),
    );
  }
}

// ---------------------------------------------------------------------------
// Loose Recycle Bin (desktop icons are hidden as a layer; the bin
// stays loose on the desktop like a normal desktop icon)
// ---------------------------------------------------------------------------

/// Loose-bin design size in logical pixels. The native window
/// is sized in physical pixels, so it scales by host DPI.
const Size kBinDesignSize = Size(84, 104);

Size binWindowSize(double hostDpr) =>
    Size(kBinDesignSize.width * hostDpr, kBinDesignSize.height * hostDpr);

String binBadgeLabel(int count) => count > 99 ? '99+' : '$count';

/// Clamp the bin's top-left so the whole window lies inside
/// one work area: the one containing/nearest its centre.
/// Minimal move; already-inside positions pass through.
Offset clampBinOffset(Offset pos, Size size, List<Rect> areas) {
  if (areas.isEmpty) return pos;
  final centre = Offset(pos.dx + size.width / 2, pos.dy + size.height / 2);
  Rect? best;
  var bestDist = double.infinity;
  for (final a in areas) {
    double over(double v) => v > 0 ? v : 0;
    final ex = over(a.left - centre.dx) > over(centre.dx - a.right)
        ? over(a.left - centre.dx)
        : over(centre.dx - a.right);
    final ey = over(a.top - centre.dy) > over(centre.dy - a.bottom)
        ? over(a.top - centre.dy)
        : over(centre.dy - a.bottom);
    final d = ex * ex + ey * ey;
    if (d < bestDist) {
      bestDist = d;
      best = a;
    }
  }
  final a = best!;
  double clampAxis(double v, double lo, double hi) =>
      v < lo ? lo : (v > hi ? (hi < lo ? lo : hi) : v);
  return Offset(
    clampAxis(pos.dx, a.left, a.right - size.width),
    clampAxis(pos.dy, a.top, a.bottom - size.height),
  );
}

/// Bin grid step in logical px, scaled by host DPI
/// (16/24/28/32 physical at 100/150/175/200%). Anchored at
/// the default bottom-left corner (14px left margin, 16px
/// bottom margin) so the default spot is exactly on-grid
/// and rows stack upward from the taskbar. Mirrors
/// snap_bin_to_grid in the host; native mirrors it too.
const double kBinGridLogical = 16;
const double kBinMarginX = 14;
const double kBinMarginY = 16;

Offset snapBinOffset(Offset pos, Size size, List<Rect> areas,
    double hostDpr) {
  if (areas.isEmpty) return pos;
  final centre = Offset(pos.dx + size.width / 2, pos.dy + size.height / 2);
  Rect? best;
  var bestDist = double.infinity;
  for (final a in areas) {
    double over(double v) => v > 0 ? v : 0;
    final ex = over(a.left - centre.dx) > over(centre.dx - a.right)
        ? over(a.left - centre.dx)
        : over(centre.dx - a.right);
    final ey = over(a.top - centre.dy) > over(centre.dy - a.bottom)
        ? over(a.top - centre.dy)
        : over(centre.dy - a.bottom);
    final d = ex * ex + ey * ey;
    if (d < bestDist) {
      bestDist = d;
      best = a;
    }
  }
  final a = best!;
  final step = kBinGridLogical * (hostDpr < 0.25 ? 0.25 : hostDpr);
  final col0 = a.left + kBinMarginX;
  final maxX = a.right - size.width;
  double sx;
  if (maxX < col0) {
    sx = maxX < a.left ? a.left : maxX;
  } else {
    var k = ((pos.dx - col0) / step).roundToDouble();
    final kMax = ((maxX - col0) / step).floorToDouble();
    if (k < 0) k = 0;
    if (k > kMax) k = kMax;
    sx = col0 + k * step;
  }
  final row0 = a.bottom - kBinMarginY - size.height;
  double sy;
  if (row0 < a.top) {
    sy = a.top;
  } else {
    var k = ((row0 - pos.dy) / step).roundToDouble();
    final kMax = ((row0 - a.top) / step).floorToDouble();
    if (k < 0) k = 0;
    if (k > kMax) k = kMax;
    sy = row0 - k * step;
  }
  return Offset(sx, sy);
}

List<Rect> binWorkAreas(Object? raw) {
  final out = <Rect>[];
  if (raw is List) {
    for (final e in raw) {
      if (e is List && e.length >= 4) {
        out.add(Rect.fromLTWH(asDouble(e[0], 0), asDouble(e[1], 0),
            asDouble(e[2], 0), asDouble(e[3], 0)));
      }
    }
  }
  return out;
}


/// Changelog toast after an automatic update: small, bottom-
/// right, dismissible, shown once (host clears the pending
/// record as it appears and auto-expires it after 90s).
class ToastPage extends StatefulWidget {
  const ToastPage({super.key, required this.host, required this.state});

  final Host host;
  final Json? state;

  @override
  State<ToastPage> createState() => _ToastPageState();
}

class _ToastPageState extends State<ToastPage> {
  bool _placed = false;

  @override
  Widget build(BuildContext context) {
    final state = widget.state;
    final toast = asJson(state?['toast']);
    final tag = asString(toast['tag']);
    final text = asString(toast['text'], 'Picket was updated.');
    if (state != null && !_placed) {
      _placed = true;
      WidgetsBinding.instance.addPostFrameCallback((_) {
        nativeCall('setGeometry', <String, dynamic>{
          'x': asDouble(state['x'], 100),
          'y': asDouble(state['y'], 100),
          'w': asDouble(state['w'], 400),
          'h': asDouble(state['h'], 170),
        });
        // Stay above normal windows until dismissed/expired;
        // pickets sink, the toast must be seen.
        nativeCall('setRaised', <String, dynamic>{'raised': true});
      });
    }
    return Scaffold(
      backgroundColor: Colors.transparent,
      body: Container(
        margin: const EdgeInsets.all(6),
        padding: const EdgeInsets.fromLTRB(16, 12, 8, 12),
        decoration: BoxDecoration(
          color: const Color.fromRGBO(16, 18, 24, 0.96),
          borderRadius: BorderRadius.circular(12),
          border: Border.all(color: kAccent.withValues(alpha: 0.55)),
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Row(
              children: <Widget>[
                const Icon(Icons.system_update_outlined,
                    size: 18, color: kAccent),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    tag.isEmpty
                        ? 'Picket updated'
                        : 'Picket updated to $tag',
                    style: const TextStyle(
                      fontSize: 14,
                      fontWeight: FontWeight.w700,
                      color: Colors.white,
                    ),
                  ),
                ),
                IconButton(
                  icon: const Icon(Icons.close, size: 18),
                  color: Colors.white70,
                  tooltip: 'Dismiss',
                  onPressed: () => widget.host
                      .send(<String, dynamic>{'type': 'dismissToast'}),
                ),
              ],
            ),
            const SizedBox(height: 4),
            Expanded(
              child: SingleChildScrollView(
                child: Text(
                  text,
                  style: const TextStyle(
                      fontSize: 12.5, color: Colors.white70),
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class RecyclePage extends StatefulWidget {
  const RecyclePage({super.key, required this.host, required this.state});

  final Host host;
  final Json? state;

  @override
  State<RecyclePage> createState() => _RecyclePageState();
}

class _RecyclePageState extends State<RecyclePage>
    with WidgetsBindingObserver {
  bool _placed = false;
  bool _userMoved = false;
  double? _placedX;
  double? _placedY;
  double? _placedDpr;
  String _placedAreasSig = '';
  String _badgeSig = '';
  bool _selected = false;
  int _deselectNonce = 0;
  Offset? _downPos;
  DateTime? _lastTapAt;
  bool _dragStarted = false;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    // Clicking another window/app takes focus: unhighlight,
    // like a real desktop icon.
    if (state != AppLifecycleState.resumed && _selected) {
      _binLog('bin-deselect', 'lifecycle=$state');
      setState(() => _selected = false);
    }
  }

  @override
  void didUpdateWidget(RecyclePage oldWidget) {
    super.didUpdateWidget(oldWidget);
    // Empty-desktop click bumps the host nonce: unhighlight.
    final nonce = asInt(widget.state?['deselectNonce'], 0);
    if (nonce != _deselectNonce) {
      _deselectNonce = nonce;
      if (_selected) {
        _binLog('bin-deselect', 'desktop-click nonce=$nonce');
        _selected = false;
      }
    }
    _place();
  }

  double get _hostDpr {
    final viewDpr =
        ui.PlatformDispatcher.instance.views.first.devicePixelRatio;
    return asDouble(widget.state?['dpiScale'], viewDpr)
        .clamp(0.5, 4)
        .toDouble();
  }

  void _place() {
    if (widget.state == null) return;
    final rawX = asDouble(widget.state?['x'], 14);
    final rawY = asDouble(widget.state?['y'], 14);
    final dpr = _hostDpr;
    final size = binWindowSize(dpr);
    final areas = binWorkAreas(widget.state?['workAreas']);
    final areasSig = areas.join(';');
    // Snap to the bin grid and clamp fully inside a work
    // area: at 200% the 208px-tall window anchored by the
    // old fixed offset slid its label under the taskbar.
    final pos = snapBinOffset(Offset(rawX, rawY), size, areas, dpr);
    final x = pos.dx;
    final y = pos.dy;
    // Re-place when the work areas or DPI change (resolution /
    // Parsec session / taskbar move). A user-dragged bin keeps
    // its spot but still resizes and re-clamps natively at its
    // current position (x/y -1).
    if (_placed &&
        _placedDpr == dpr &&
        _placedAreasSig == areasSig &&
        (_userMoved || (_placedX == x && _placedY == y))) {
      return;
    }
    final resizeOnly = _placed && _userMoved;
    _placed = true;
    _placedX = x;
    _placedY = y;
    _placedDpr = dpr;
    _placedAreasSig = areasSig;
    _binLog('bin-clamp',
        'rect=${resizeOnly ? 'current' : '$x,$y'} ${size.width}x${size.height} '
        'want=$rawX,$rawY work=${areas.isEmpty ? 'none' : areas.first} '
        'dpr=$dpr grid=${kBinGridLogical * dpr} '
        'clamped=${!resizeOnly && (x != rawX || y != rawY)} '
        'snapped=${!resizeOnly && (x != rawX || y != rawY)} '
        'userMoved=$_userMoved');
    WidgetsBinding.instance.addPostFrameCallback((_) {
      nativeCall('setGeometry', <String, dynamic>{
        'x': resizeOnly ? -1 : x,
        'y': resizeOnly ? -1 : y,
        'w': size.width,
        'h': size.height,
      });
    });
  }

  void _binLog(String event, [String detail = '']) {
    diagLog('${DateTime.now().toIso8601String()} '
        'picket="Recycle Bin" event=$event'
        '${detail.isEmpty ? '' : ' $detail'}');
  }

  void _menu() {
    // Host shows a native menu; a Flutter popup in this tiny
    // window clips text and can never be dismissed from outside.
    _binLog('bin-menu-request');
    widget.host.send(<String, dynamic>{'type': 'recycleMenu'});
  }

  @override
  Widget build(BuildContext context) {
    _place();
    final icon = asString(widget.state?['icon']);
    final count = asInt(widget.state?['count'], 0);
    final viewDpr =
        ui.PlatformDispatcher.instance.views.first.devicePixelRatio;
    final hostDpr = _hostDpr;
    final scale = hostDpr / viewDpr;
    if (count > 0) {
      final sig = 'count=$count hostDpr=$hostDpr viewDpr=$viewDpr';
      if (sig != _badgeSig) {
        _badgeSig = sig;
        final win = binWindowSize(hostDpr);
        _binLog('bin-badge',
            '$sig window=${win.width}x${win.height} label=${binBadgeLabel(count)}');
      }
    }
    return Scaffold(
      backgroundColor: Colors.transparent,
      body: LayoutBuilder(
        builder: (context, cons) => Transform.scale(
          scale: scale,
          alignment: Alignment.topLeft,
          child: SizedBox(
            width: cons.maxWidth / scale,
            height: cons.maxHeight / scale,
            child: Listener(
        behavior: HitTestBehavior.opaque,
        onPointerDown: (PointerDownEvent e) {
          if (e.buttons & 2 != 0) {
            _menu();
            return;
          }
          _downPos = e.localPosition;
          _dragStarted = false;
          _binLog('bin-pointer-down', 'buttons=${e.buttons}');
          setState(() => _selected = true);
        },
        onPointerMove: (PointerMoveEvent e) {
          final down = _downPos;
          if (down == null || _dragStarted) return;
          if ((e.localPosition - down).distance > 6) {
            _dragStarted = true;
            _userMoved = true;
            // Native runs the modal drag, snaps the bin to
            // its monitor's grid on release, and answers
            // with the settled rect to persist.
            unawaited(() async {
              final rect = await nativeCallMap('startDrag');
              if (rect == null) return;
              final x = asDouble(rect['x'], 0);
              final y = asDouble(rect['y'], 0);
              _binLog('bin-grid',
                  'rect=$x,$y grid=${kBinGridLogical * _hostDpr} '
                  'dpr=$_hostDpr snapped=true');
              widget.host.send(<String, dynamic>{
                'type': 'binMoved',
                'x': x,
                'y': y,
              });
            }());
          }
        },
        onPointerUp: (PointerUpEvent e) {
          final down = _downPos;
          _downPos = null;
          if (down == null || _dragStarted) return;
          if ((e.localPosition - down).distance > 6) return;
          final now = DateTime.now();
          if (_lastTapAt != null &&
              now.difference(_lastTapAt!) <
                  const Duration(milliseconds: 500)) {
            _lastTapAt = null;
            _binLog('bin-double-tap-open');
            widget.host.send(<String, dynamic>{'type': 'openRecycle'});
          } else {
            _lastTapAt = now;
          }
        },
        onPointerCancel: (PointerCancelEvent e) {
          _downPos = null;
          _dragStarted = false;
        },
        child: Container(
          margin: const EdgeInsets.all(2),
          decoration: BoxDecoration(
            color: _selected
                ? kAccent.withValues(alpha: 0.35)
                : Colors.transparent,
            borderRadius: BorderRadius.circular(6),
          ),
          child: Column(
            mainAxisAlignment: MainAxisAlignment.center,
            children: <Widget>[
              Stack(
                clipBehavior: Clip.none,
                children: <Widget>[
                  if (icon.isNotEmpty)
                    Image.file(File(icon),
                        width: 48, height: 48, fit: BoxFit.contain,
                        cacheWidth: (48 *
                                MediaQuery.devicePixelRatioOf(context))
                            .round(),
                        cacheHeight: (48 *
                                MediaQuery.devicePixelRatioOf(context))
                            .round())
                  else
                    Icon(count > 0 ? Icons.delete : Icons.delete_outline,
                        size: 48, color: Colors.white),
                  // Full indication: item-count badge, only when
                  // the bin actually holds something.
                  if (count > 0)
                    Positioned(
                      // Inside the 84-wide design window with
                      // margin to spare at any count/DPI: icon
                      // right edge is x=66, badge ends at 74.
                      top: -6,
                      right: -8,
                      child: Container(
                        key: const ValueKey<String>('bin-badge'),
                        constraints: const BoxConstraints(minWidth: 18),
                        padding: const EdgeInsets.symmetric(
                            horizontal: 5, vertical: 1),
                        decoration: BoxDecoration(
                          color: const Color.fromRGBO(0, 0, 0, 0.8),
                          borderRadius: BorderRadius.circular(8),
                          border: Border.all(
                              color: const Color.fromRGBO(
                                  255, 255, 255, 0.7)),
                        ),
                        child: Text(
                          binBadgeLabel(count),
                          textAlign: TextAlign.center,
                          style: const TextStyle(
                            fontSize: 10,
                            height: 1.2,
                            fontWeight: FontWeight.w700,
                            color: Colors.white,
                          ),
                        ),
                      ),
                    ),
                ],
              ),
              const SizedBox(height: 4),
              const Text(
                'Recycle Bin',
                textAlign: TextAlign.center,
                style: TextStyle(
                  fontSize: 11,
                  color: Colors.white,
                  shadows: <Shadow>[
                    Shadow(color: Colors.black, blurRadius: 4),
                  ],
                ),
              ),
            ],
          ),
        ),
            ),
          ),
        ),
      ),
    );
  }
}

// ---------------------------------------------------------------------------
// Settings window
// ---------------------------------------------------------------------------

class _TabDef {
  const _TabDef(this.title, this.icon, this.description);
  final String title;
  final IconData icon;
  final String description;
}

const List<_TabDef> kSettingsTabs = <_TabDef>[
  _TabDef('Welcome', Icons.waving_hand_outlined,
      'Group icons on your desktop, access folders from your desktop, and scroll them smoothly.'),
  _TabDef('Personalization', Icons.palette_outlined,
      "Customize your picket groups' background color & style."),
  _TabDef('Folder Portals', Icons.folder_open_outlined,
      'Access the contents of any folder directly from the desktop.'),
  _TabDef('Peek', Icons.visibility_outlined,
      'Bring pickets to the top instantly with hotkeys.'),
  _TabDef('Hide', Icons.visibility_off_outlined,
      'Quickly hide & show desktop icons by double-clicking blank space.'),
  _TabDef('Rollup', Icons.unfold_less_outlined,
      'Collapse a picket into its titlebar; hover to reveal.'),
  _TabDef('Tabs', Icons.tab_outlined,
      'Combine multiple picket groups into one tabbed group.'),
  _TabDef('Pages', Icons.view_carousel_outlined,
      'Multiple screens of icons, like pages on a phone.'),
  _TabDef('Rules', Icons.rule_outlined,
      'Automatically sort icons into groups by type, name, or criteria.'),
  _TabDef('Layout', Icons.dashboard_outlined,
      'Backups, snapping, and layout settings.'),
  _TabDef('About', Icons.info_outline,
      'Picket — free forever, smooth scrolling.'),
];

class SettingsPage extends StatefulWidget {
  const SettingsPage({super.key, required this.host, required this.state});

  final Host host;
  final Json? state;

  @override
  State<SettingsPage> createState() => _SettingsPageState();
}

class _SettingsPageState extends State<SettingsPage>
    with WidgetsBindingObserver {
  int _tab = 0;
  bool _tabRestored = false;
  // Optimistic updater-button lock: set in the same frame as
  // the press, cleared when the host reports a terminal state
  // (or, if the host never reports busy, after a timeout).
  String _updatePressed = '';
  bool _updateSawBusy = false;
  String _updateTerminalAtPress = '';
  Timer? _updatePressTimer;
  String _lastNavLogKey = '';
  int _lastNavLogMs = 0;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    // Minimized/hidden settings: host suspends state builds
    // and sends until we report visible again (instant
    // restore with everything that changed meanwhile).
    // Inactive (unfocused but on screen) keeps updating.
    widget.host.send(<String, dynamic>{
      'type': 'windowVisibility',
      'visible': !lifecycleHidden(state),
    });
  }

  @override
  void didUpdateWidget(SettingsPage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (_updatePressed.isNotEmpty) {
      final busy = asBool(_state['updateBusy'], false) ||
          asBool(_state['updateNowBusy'], false);
      final terminal = asString(_state['updateTerminal']);
      if (busy) _updateSawBusy = true;
      if ((_updateSawBusy && !busy) ||
          (terminal.isNotEmpty &&
              terminal != _updateTerminalAtPress)) {
        _updatePressed = '';
        _updateSawBusy = false;
        _updatePressTimer?.cancel();
      }
    }
    if (!_tabRestored && widget.state != null) {
      _tabRestored = true;
      final tab = asInt(_state['restoreTab'], 0);
      if (tab > 0 && tab < kSettingsTabs.length) {
        _tab = tab;
        _navActionLog('nav:${kSettingsTabs[tab].title}',
            'nav enter: ${kSettingsTabs[tab].title} (source=restore)');
      } else if (tab != 0) {
        diagLog('${DateTime.now().toIso8601String()} WARNING: '
            'nav mismatch: restore tab $tab outside '
            '0..${kSettingsTabs.length - 1}');
      }
    }
  }
  final GlobalKey _shotKey = GlobalKey();
  final TextEditingController _portalPath = TextEditingController();
  final TextEditingController _groupTitle = TextEditingController();
  final TextEditingController _ruleName = TextEditingController();
  final TextEditingController _ruleFence = TextEditingController();

  // Local slider values while dragging (host echo would lag the thumb);
  // the value is sent onChangeEnd.
  final Map<String, double> _sliderLocal = <String, double>{};

  Json get _state => widget.state ?? const <String, dynamic>{};
  Json get _config => asJson(_state['config']);
  bool get _light => asBool(_config['light_theme'], false);

  Color get _bg =>
      _light ? const Color.fromRGBO(242, 242, 245, 1) : const Color.fromRGBO(8, 8, 10, 1);
  Color get _sidebarBg =>
      _light ? const Color.fromRGBO(232, 232, 238, 1) : const Color.fromRGBO(4, 4, 6, 1);
  Color get _cardBg =>
      _light ? Colors.white : const Color.fromRGBO(22, 22, 28, 1);
  Color get _border => _light
      ? const Color.fromRGBO(0, 0, 0, 0.10)
      : Colors.white.withValues(alpha: 0.08);
  Color get _text => _light ? const Color.fromRGBO(24, 24, 30, 1) : Colors.white;
  Color get _muted => _light
      ? const Color.fromRGBO(95, 95, 110, 1)
      : const Color.fromRGBO(160, 160, 175, 1);

  bool _cfgBool(String key, bool fallback) => asBool(_config[key], fallback);
  double _cfgDouble(String key, double fallback) =>
      asDouble(_config[key], fallback);

  void _set(String key, Object? value) {
    // Key only, never the value: values can be paths/titles.
    _navActionLog('set:$key',
        'setting hit: $key (screen=${kSettingsTabs[_tab].title})');
    widget.host.send(
      <String, dynamic>{'type': 'set', 'key': key, 'value': value},
    );
  }

  // Screen enter / button hit logging, throttled and sanitized
  // (diagLog redacts user paths and IPs).
  void _navActionLog(String key, String line) {
    final nowMs = DateTime.now().millisecondsSinceEpoch;
    if (!shouldLogNavAction(
        lastKey: _lastNavLogKey,
        lastMs: _lastNavLogMs,
        key: key,
        nowMs: nowMs)) {
      return;
    }
    _lastNavLogKey = key;
    _lastNavLogMs = nowMs;
    diagLog('${DateTime.now().toIso8601String()} $line');
  }

  void _selectTab(int index, String source) {
    final warning = navMismatchWarning(
      selectedIndex: index,
      tabTitles: kSettingsTabs.map((t) => t.title).toList(),
      contentTitles: const <String>[
        'Personalization', 'Folder Portals', 'Peek', 'Hide',
        'Rollup', 'Tabs', 'Pages', 'Rules', 'Layout', 'About',
        'Welcome',
      ],
    );
    if (warning != null) {
      diagLog('${DateTime.now().toIso8601String()} WARNING: '
          '$warning (source=$source)');
      return;
    }
    final from = kSettingsTabs[_tab].title;
    final to = kSettingsTabs[index].title;
    _navActionLog(
        'nav:$to', 'nav enter: $from -> $to (source=$source)');
    setState(() => _tab = index);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && _tab != index) {
        diagLog('${DateTime.now().toIso8601String()} WARNING: '
            'nav mismatch: selected $to but '
            '${kSettingsTabs[_tab].title} is showing '
            '(source=$source)');
      }
    });
  }

  void _action(String name, [Map<String, dynamic>? extra]) {
    // Name and extra keys only: values can carry paths/URLs.
    _navActionLog(
        'action:$name',
        'button hit: $name '
        '(screen=${kSettingsTabs[_tab].title}'
        '${extra == null || extra.isEmpty ? '' : ', keys=${extra.keys.join(',')}'})');
    widget.host.send(<String, dynamic>{
      'type': 'action',
      'name': name,
      ...?extra,
    });
  }

  bool get _updaterLocked =>
      _updatePressed.isNotEmpty ||
      asBool(_state['updateBusy'], false);
  bool get _updateNowLocked =>
      _updatePressed.isNotEmpty ||
      asBool(_state['updateNowBusy'], false);
  String get _updaterProgress {
    final host = asString(_state['updateProgress']);
    if (host.isNotEmpty) return host;
    return _updatePressed.isNotEmpty ? 'Working…' : '';
  }

  // Lock first, then send: the buttons disable in this frame,
  // so a double-click cannot send the action twice. The host
  // dedupes too, in case a press was already in flight.
  void _updaterAction(String name) {
    if (_updaterLocked && name != 'updateNow') return;
    if (name == 'updateNow' && _updateNowLocked) return;
    setState(() {
      _updatePressed = name;
      _updateSawBusy = false;
      _updateTerminalAtPress = asString(_state['updateTerminal']);
    });
    _updatePressTimer?.cancel();
    _updatePressTimer = Timer(const Duration(seconds: 45), () {
      if (mounted && !_updateSawBusy) {
        setState(() => _updatePressed = '');
      }
    });
    _action(name);
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _portalPath.dispose();
    _groupTitle.dispose();
    _ruleName.dispose();
    _ruleFence.dispose();
    _updatePressTimer?.cancel();
    super.dispose();
  }

  Future<bool> _screenshot([String? name]) async {
    try {
      final boundary =
          _shotKey.currentContext?.findRenderObject() as RenderRepaintBoundary?;
      if (boundary == null) {
        diagLog('${DateTime.now().toIso8601String()} capture '
            'section=${name ?? 'current'} FAILED no boundary');
        return false;
      }
      final image = await boundary.toImage(pixelRatio: 2);
      final bytes = await image.toByteData(format: ui.ImageByteFormat.png);
      if (bytes == null) {
        diagLog('${DateTime.now().toIso8601String()} capture '
            'section=${name ?? 'current'} FAILED no png bytes');
        return false;
      }
      final png = bytes.buffer.asUint8List();
      // Write straight to Downloads instead of shipping megabytes
      // of base64 PNG over the host socket: with capture-all the
      // queued socket writes never landed as saved files (only
      // the host-driven desktop shots did). The host tells us the
      // real Downloads folder (it may be redirected, e.g. D:).
      final downloads = asString(_state['downloadsDir']);
      if (downloads.isNotEmpty) {
        final fileName = (name == null || name.isEmpty)
            ? 'picket-settings.png'
            : 'picket-settings-$name.png';
        final sep = downloads.endsWith('\\') ? '' : '\\';
        final path = '$downloads$sep$fileName';
        await File(path).writeAsBytes(png, flush: true);
        diagLog('${DateTime.now().toIso8601String()} capture '
            'section=${name ?? 'current'} saved Downloads/$fileName '
            '(${png.length} bytes) ${image.width}x${image.height}');
        return true;
      }
      _action('screenshot', <String, dynamic>{
        'pngBase64': base64Encode(png),
        if (name != null) 'name': name,
      });
      await widget.host.flush();
      diagLog('${DateTime.now().toIso8601String()} capture '
          'section=${name ?? 'current'} sent '
          '${image.width}x${image.height}');
      return true;
    } catch (e) {
      diagLog('${DateTime.now().toIso8601String()} capture '
          'section=${name ?? 'current'} FAILED $e');
      return false;
    }
  }

  /// Capture every settings section to Downloads with stable names
  /// (picket-settings-welcome.png, -personalization.png, ...),
  /// then return to the section the user was on.
  Future<void> _copyDiagnostics() async {
    try {
      await flushDiagLog();
      final raw = await File(diagnosticsLogPath()).readAsString();
      final health = asString(_state['health']);
      if (health.isNotEmpty) _lastHealthLine = health;
      final text = diagnosticsCopyText(raw, healthLine: health);
      await Clipboard.setData(ClipboardData(
          text: text.isEmpty ? 'No diagnostics log yet.' : text));
    } catch (_) {
      await Clipboard.setData(
          const ClipboardData(text: 'No diagnostics log yet.'));
    }
  }

  /// Open a prefilled GitHub issue draft with the log tail.
  /// Draft only: reviewing and submitting happen in the
  /// browser, by the user — nothing uploads from here.
  Future<void> _sendDiagnostics() async {
    await flushDiagLog();
    var text = '';
    try {
      text = await File(diagnosticsLogPath()).readAsString();
    } catch (_) {}
    diagLog('${DateTime.now().toIso8601String()} send-log '
        'issue draft opened');
    final health = asString(_state['health']);
    if (health.isNotEmpty) _lastHealthLine = health;
    _action('openUrl', <String, dynamic>{
      'url': sendLogIssueUrl(text, _appVersion, healthLine: health),
    });
  }

  Future<void> _screenshotAll() async {
    final original = _tab;
    diagLog('${DateTime.now().toIso8601String()} capture-all start '
        'tabs=${kSettingsTabs.length} fromTab=$original');
    var saved = 0;
    for (var i = 0; i < kSettingsTabs.length; i++) {
      if (!mounted) return;
      _selectTab(i, 'capture-all');
      await WidgetsBinding.instance.endOfFrame;
      // Let the section lay out and paint before capturing.
      await Future<void>.delayed(const Duration(milliseconds: 150));
      await WidgetsBinding.instance.endOfFrame;
      final slug = kSettingsTabs[i].title
          .toLowerCase()
          .replaceAll(RegExp(r'[^a-z0-9]+'), '-');
      diagLog('${DateTime.now().toIso8601String()} capture-all '
          'tab=${kSettingsTabs[i].title} slug=$slug');
      final ok = await _screenshot(slug);
      if (ok) saved++;
      if (!ok) {
        diagLog('${DateTime.now().toIso8601String()} capture-all '
            'tab=${kSettingsTabs[i].title} FAILED');
      }
    }
    diagLog('${DateTime.now().toIso8601String()} capture-all '
        'tabs done saved=$saved/${kSettingsTabs.length}, '
        'desktop shots next (rolled, then expanded)');
    await flushDiagLog();
    // Then the desktop itself and the desktop with pickets open.
    // The host hides this window and drives those two shots, then
    // reopens settings on the original tab.
    _action('captureDesktopAll', <String, dynamic>{'tab': original});
  }

  // --- Shared building blocks ------------------------------------------------

  Widget _card(String? title, List<Widget> children) {
    return Container(
      margin: const EdgeInsets.only(bottom: 14),
      padding: const EdgeInsets.all(16),
      decoration: BoxDecoration(
        color: _cardBg,
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: _border),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          if (title != null) ...<Widget>[
            Text(
              title,
              style: TextStyle(
                fontSize: 15,
                fontWeight: FontWeight.w700,
                color: _text,
              ),
            ),
            const SizedBox(height: 10),
          ],
          ...children,
        ],
      ),
    );
  }

  Widget _check(String label, bool value, ValueChanged<bool> onChanged,
      {String? subtitle}) {
    return InkWell(
      onTap: () => onChanged(!value),
      borderRadius: BorderRadius.circular(8),
      child: Padding(
        padding: const EdgeInsets.symmetric(vertical: 3),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            SizedBox(
              width: 32,
              height: 32,
              child: Checkbox(
                value: value,
                onChanged: (bool? v) => onChanged(v ?? false),
                visualDensity: VisualDensity.compact,
              ),
            ),
            Expanded(
              child: Padding(
                padding: const EdgeInsets.only(top: 6),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Text(label, style: TextStyle(fontSize: 14, color: _text)),
                    if (subtitle != null)
                      Text(subtitle,
                          style: TextStyle(fontSize: 12, color: _muted)),
                  ],
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }

  Widget _cfgCheck(String key, String label, bool fallback,
      {String? subtitle}) {
    return _check(
      label,
      _cfgBool(key, fallback),
      (bool v) => _set(key, v),
      subtitle: subtitle,
    );
  }

  Widget _slider(String key, String label, double min, double max,
      double fallback, String Function(double) format) {
    final value = (_sliderLocal[key] ?? _cfgDouble(key, fallback))
        .clamp(min, max)
        .toDouble();
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 4),
      child: Row(
        children: <Widget>[
          SizedBox(
            width: 150,
            child: Text(label, style: TextStyle(fontSize: 14, color: _text)),
          ),
          Expanded(
            child: Slider(
              value: value,
              min: min,
              max: max,
              onChanged: (double v) =>
                  setState(() => _sliderLocal[key] = v),
              onChangeEnd: (double v) {
                _set(key, v);
                setState(() => _sliderLocal.remove(key));
              },
            ),
          ),
          SizedBox(
            width: 56,
            child: Text(
              format(value),
              textAlign: TextAlign.right,
              style: TextStyle(fontSize: 13, color: _muted),
            ),
          ),
        ],
      ),
    );
  }

  Widget _primaryButton(String label, VoidCallback onPressed,
      {IconData? icon, bool enabled = true}) {
    return FilledButton.icon(
      style: FilledButton.styleFrom(backgroundColor: kAccent),
      onPressed: enabled
          ? () {
              _navActionLog('button:$label',
                  'button hit: $label '
                  '(screen=${kSettingsTabs[_tab].title})');
              onPressed();
            }
          : null,
      icon: icon == null ? const SizedBox.shrink() : Icon(icon, size: 16),
      label: Text(label),
    );
  }

  Widget _button(String label, VoidCallback onPressed,
      {IconData? icon, bool enabled = true}) {
    return OutlinedButton.icon(
      style: OutlinedButton.styleFrom(
        foregroundColor: _text,
        side: BorderSide(color: _border),
      ),
      onPressed: enabled
          ? () {
              _navActionLog('button:$label',
                  'button hit: $label '
                  '(screen=${kSettingsTabs[_tab].title})');
              onPressed();
            }
          : null,
      icon: icon == null ? const SizedBox.shrink() : Icon(icon, size: 16),
      label: Text(label),
    );
  }

  Widget _bullet(String text) {
    return Padding(
      padding: const EdgeInsets.only(bottom: 6),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Text('•  ', style: TextStyle(color: kAccent, fontSize: 14)),
          Expanded(
            child: Text(text, style: TextStyle(fontSize: 14, color: _text)),
          ),
        ],
      ),
    );
  }

  Widget _textField(
    TextEditingController controller,
    String hint, {
    VoidCallback? onSubmitted,
  }) {
    return TextField(
      controller: controller,
      style: TextStyle(fontSize: 14, color: _text),
      decoration: InputDecoration(
        hintText: hint,
        hintStyle: TextStyle(color: _muted),
        isDense: true,
        contentPadding:
            const EdgeInsets.symmetric(horizontal: 10, vertical: 10),
        filled: true,
        fillColor: _light
            ? const Color.fromRGBO(242, 242, 245, 1)
            : Colors.white.withValues(alpha: 0.05),
        border: OutlineInputBorder(
          borderRadius: BorderRadius.circular(8),
          borderSide: BorderSide(color: _border),
        ),
        enabledBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(8),
          borderSide: BorderSide(color: _border),
        ),
        focusedBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(8),
          borderSide: const BorderSide(color: kAccent),
        ),
      ),
      onSubmitted: (_) => onSubmitted?.call(),
    );
  }

  static const List<List<int>> _swatches = <List<int>>[
    <int>[0, 0, 0],
    <int>[38, 28, 64],
    <int>[16, 32, 54],
    <int>[14, 42, 32],
    <int>[54, 20, 24],
    <int>[40, 40, 46],
    <int>[70, 50, 20],
    <int>[20, 48, 52],
  ];

  Widget _colorRow(String label, String key, List<int> fallback) {
    final current = asRgb(_config[key], fallback);
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 4),
      child: Row(
        children: <Widget>[
          SizedBox(
            width: 150,
            child: Text(label, style: TextStyle(fontSize: 14, color: _text)),
          ),
          for (final rgb in _swatches)
            Padding(
              padding: const EdgeInsets.only(right: 8),
              child: InkWell(
                onTap: () => _set(key, rgb),
                borderRadius: BorderRadius.circular(8),
                child: Container(
                  width: 30,
                  height: 30,
                  decoration: BoxDecoration(
                    color: rgbColor(rgb),
                    borderRadius: BorderRadius.circular(8),
                    border: Border.all(
                      color: rgbEquals(current, rgb)
                          ? kAccent
                          : _border,
                      width: rgbEquals(current, rgb) ? 2.5 : 1,
                    ),
                  ),
                  child: rgbEquals(current, rgb)
                      ? const Icon(Icons.check, size: 16, color: Colors.white)
                      : null,
                ),
              ),
            ),
          _button('Custom…', () => unawaited(_rgbDialog(label, key, current))),
        ],
      ),
    );
  }

  Future<void> _rgbDialog(String label, String key, List<int> initial) async {
    var r = initial[0].toDouble();
    var g = initial[1].toDouble();
    var b = initial[2].toDouble();
    final result = await showDialog<List<int>>(
      context: context,
      builder: (BuildContext context) {
        return StatefulBuilder(
          builder: (BuildContext context, StateSetter setLocal) {
            Widget channel(String name, double value,
                ValueChanged<double> onChanged) {
              return Row(
                children: <Widget>[
                  SizedBox(width: 24, child: Text(name)),
                  Expanded(
                    child: Slider(
                      value: value,
                      min: 0,
                      max: 255,
                      divisions: 255,
                      onChanged: (double v) => setLocal(() => onChanged(v)),
                    ),
                  ),
                  SizedBox(
                    width: 36,
                    child: Text('${value.round()}',
                        textAlign: TextAlign.right),
                  ),
                ],
              );
            }

            return AlertDialog(
              title: Text(label),
              content: SizedBox(
                width: 340,
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  children: <Widget>[
                    Container(
                      height: 54,
                      decoration: BoxDecoration(
                        color: Color.fromRGBO(
                            r.round(), g.round(), b.round(), 1),
                        borderRadius: BorderRadius.circular(10),
                        border: Border.all(color: kAccent),
                      ),
                    ),
                    const SizedBox(height: 12),
                    channel('R', r, (double v) => r = v),
                    channel('G', g, (double v) => g = v),
                    channel('B', b, (double v) => b = v),
                  ],
                ),
              ),
              actions: <Widget>[
                TextButton(
                  onPressed: () => Navigator.of(context).pop(),
                  child: const Text('Cancel'),
                ),
                FilledButton(
                  style: FilledButton.styleFrom(backgroundColor: kAccent),
                  onPressed: () => Navigator.of(context).pop(
                    <int>[r.round(), g.round(), b.round()],
                  ),
                  child: const Text('Apply'),
                ),
              ],
            );
          },
        );
      },
    );
    if (result != null) _set(key, result);
  }

  // --- Tab contents ----------------------------------------------------------

  List<Widget> _welcomeTab() {
    final firstLaunch = asBool(_state['firstLaunch'], false);
    final hasBackup = asBool(_state['hasBackup'], false);
    return <Widget>[
      _card('Getting started', <Widget>[
        _bullet('Draw a rectangle on your desktop holding left + right '
            'mouse to create a picket.'),
        _bullet('Mouse over a picket title to expand it.'),
        _bullet('Drag a picket by its titlebar; drag any edge or corner '
            'to resize.'),
        _bullet('Right-click a picket title for Rename, View, Sort by, '
            'and Configure.'),
        _bullet('Drag icons between pickets, or out to the desktop.'),
      ]),
      if (firstLaunch)
        _card('First launch', <Widget>[
          Text(
            'Auto-group your desktop icons into Programs, Documents, '
            'and Folders?',
            style: TextStyle(fontSize: 14, color: _text),
          ),
          const SizedBox(height: 12),
          Wrap(
            spacing: 10,
            runSpacing: 8,
            children: <Widget>[
              _primaryButton('Auto-group my desktop icons',
                  () => _action('autogroup')),
              _button('No thanks', () => _action('noAutogroup')),
            ],
          ),
        ]),
      if (hasBackup)
        _card('Backup file found', <Widget>[
          Text(
            'Import from a backup file — picket positions, titles, '
            'which icons go where, and (from a Picket backup) your '
            'settings and customization. This replaces the '
            'current pickets.',
            style: TextStyle(fontSize: 14, color: _text),
          ),
          const SizedBox(height: 12),
          Wrap(
            spacing: 10,
            runSpacing: 8,
            children: <Widget>[
              _primaryButton('Import from a backup file',
                  () => _action('importLatest'),
                  icon: Icons.download_outlined),
              _button('Choose backup file…',
                  () => _action('importPicker')),
            ],
          ),
        ]),
      _card('Homestead widgets', <Widget>[
        Text(
          'Show weather, thermostat, car, cameras and devices '
          'from the Homestead app running on this PC. Lighting, '
          'smart plugs and scenes stay in Homestead.',
          style: TextStyle(fontSize: 14, color: _text),
        ),
        const SizedBox(height: 8),
        _cfgCheck('homestead_widgets', 'Enable Homestead widgets', true),
        const SizedBox(height: 8),
        Text(
          'Camera frame rate and quality are linked with Homestead: '
          'change them in either app and the other follows.',
          style: TextStyle(fontSize: 13, color: _text),
        ),
        const SizedBox(height: 8),
        Wrap(spacing: 10, runSpacing: 8, children: <Widget>[
          _button('Add Homestead widget picket',
              () => _action('addHomesteadWidget'),
              icon: Icons.widgets_outlined),
          _button('Get Homestead on GitHub',
              () => _action('openUrl', <String, dynamic>{
                    'url': 'https://github.com/shawnrodis/Homestead',
                  }),
              icon: Icons.open_in_new),
        ]),
      ]),
      _card('Basic options', <Widget>[
        _check(
          'Enable Picket',
          !_cfgBool('hidden', false),
          (bool v) => _set('hidden', !v),
        ),
        _cfgCheck('create_gesture',
            'Create pickets by drawing with left + right mouse', true),
        _cfgCheck('hide_desktop_icons',
            'Hide desktop icons (icons live in pickets)', true),
        _cfgCheck('win_d_hide', 'Win+D hides/shows pickets instantly', false),
        _cfgCheck('start_with_windows', 'Start with Windows', true),
        _cfgCheck('server_mode',
            'Server mode (low power: slower polling, no animations, '
            'widgets paused, near-idle while locked)', false),
        const SizedBox(height: 10),
        Wrap(
          spacing: 10,
          runSpacing: 8,
          children: <Widget>[
            _button('Hide / show pickets', () => _action('toggleHidden')),
            _button('Peek', () => _action('peek')),
            _button('Screenshot', () => unawaited(_screenshot()),
                icon: Icons.photo_camera_outlined),
          ],
        ),
      ]),
    ];
  }

  List<Widget> _personalizationTab() {
    return <Widget>[
      _card('Background color', <Widget>[
        _colorRow('Background', 'tint', const <int>[0, 0, 0]),
        _slider('opacity', 'Transparency', 0.2, 1.0, 1.0,
            (double v) => '${(v * 100).round()}%'),
      ]),
      _card('Icons', <Widget>[
        _slider('icon_size', 'Icon size', 24, 64, 40,
            (double v) => '${v.round()}px'),
      ]),
      _card('Titlebars', <Widget>[
        _slider('titlebar_height', 'Title bar height', 28, 72, 72,
            (double v) => '${v.round()}px'),
        _cfgCheck('show_titles', 'Always visible', true),
        _colorRow('Titlebar color', 'titlebar_tint', const <int>[0, 0, 0]),
      ]),
      _card('Additional tweaks', <Widget>[
        _cfgCheck('hide_scrollbars', 'Hide scrollbars until mouseover', true),
        _cfgCheck('fade_until_mouseover', 'Fade pickets until mouseover', false),
        _cfgCheck('blur_background', 'Blur / frosted background', true),
        _cfgCheck('light_theme', 'Light theme', false),
        _slider('corner_radius', 'Corner radius', 0, 24, 8,
            (double v) => '${v.round()}px'),
        _cfgCheck('hide_shortcut_arrows',
            'Hide shortcut arrows (needs Explorer restart)', false),
      ]),
    ];
  }

  List<Widget> _portalsTab() {
    final fences = asList(_config['fences']).map(asJson).toList();
    void addPortal() {
      final path = _portalPath.text.trim();
      if (path.isEmpty) return;
      _action('addPortal', <String, dynamic>{'path': path});
      _portalPath.clear();
    }

    void addGroup() {
      final title = _groupTitle.text.trim();
      if (title.isEmpty) return;
      _action('addGroup', <String, dynamic>{'title': title});
      _groupTitle.clear();
    }

    return <Widget>[
      _card('Folder portal', <Widget>[
        Text(
          'Access the contents of any folder directly from the desktop '
          'in a live view.',
          style: TextStyle(fontSize: 14, color: _text),
        ),
        const SizedBox(height: 12),
        Row(
          children: <Widget>[
            Text('Folder:', style: TextStyle(fontSize: 14, color: _text)),
            const SizedBox(width: 10),
            Expanded(
              child: _textField(_portalPath, r'C:\Users\…\Documents',
                  onSubmitted: addPortal),
            ),
            const SizedBox(width: 10),
            _primaryButton('Add folder portal', addPortal),
          ],
        ),
      ]),
      _card('Settings', <Widget>[
        _cfgCheck('inherit_portal_view', 'Inherit view mode from parent', true),
      ]),
      _card('Pickets', <Widget>[
        if (fences.isEmpty)
          Text('No pickets yet.',
              style: TextStyle(fontSize: 14, color: _muted)),
        for (final fence in fences)
          Padding(
            padding: const EdgeInsets.symmetric(vertical: 3),
            child: Row(
              children: <Widget>[
                Icon(Icons.dashboard_outlined, size: 16, color: _muted),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    '${asString(fence['title'], 'Picket')} — '
                    '${asDouble(fence['w'], 0).round()}x'
                    '${asDouble(fence['h'], 0).round()} at '
                    '${asDouble(fence['x'], 0).round()},'
                    '${asDouble(fence['y'], 0).round()}',
                    style: TextStyle(fontSize: 14, color: _text),
                  ),
                ),
              ],
            ),
          ),
        const SizedBox(height: 10),
        Row(
          children: <Widget>[
            Expanded(
              child: _textField(_groupTitle, 'New group title',
                  onSubmitted: addGroup),
            ),
            const SizedBox(width: 10),
            _button('Add group picket', addGroup),
          ],
        ),
      ]),
    ];
  }

  List<Widget> _peekTab() {
    return <Widget>[
      _card('Taskbar icon', <Widget>[
        _cfgCheck('peek_taskbar_icon',
            'Add "Show pickets" icon to my taskbar', false),
      ]),
      _card('Hot corner', <Widget>[
        _cfgCheck('peek_hot_corner',
            'Show pickets by clicking the lower right corner of your screen',
            false),
      ]),
      _card('Hot keys', <Widget>[
        _cfgCheck('peek_hotkeys', 'Show pickets with hotkeys', true),
        const SizedBox(height: 6),
        Text('Show pickets (toggle):        Win + Space',
            style: TextStyle(fontSize: 14, color: _text)),
        const SizedBox(height: 4),
        Text('Show pickets (press & hold):  Win + Control + Space',
            style: TextStyle(fontSize: 14, color: _text)),
        const SizedBox(height: 10),
        _button('Peek now', () => _action('peek')),
      ]),
    ];
  }

  List<Widget> _hideTab() {
    return <Widget>[
      _card('Settings', <Widget>[
        _cfgCheck('quick_hide_enabled', 'Enabled', false),
        Text(
          'Hide all desktop icons and picket groups by double-clicking '
          'blank space on your desktop.',
          style: TextStyle(fontSize: 13, color: _muted),
        ),
        const SizedBox(height: 10),
        _button('Hide / show pickets', () => _action('toggleHidden')),
      ]),
    ];
  }

  List<Widget> _rollupTab() {
    return <Widget>[
      _card(null, <Widget>[
        _bullet('Double-click a picket titlebar to roll it up'),
        _bullet('Pickets at the top edge of the screen start rolled up'),
        _bullet('Move mouse over the titlebar to reveal'),
      ]),
      _card('Settings', <Widget>[
        _cfgCheck('rollup_enabled', 'Enabled', true),
        _cfgCheck('rollup_double_click',
            'Double-click picket titlebar to enable/disable roll-up', true),
        _cfgCheck('rollup_edge_dock',
            'Roll up picket groups placed on edge of screen', true),
      ]),
    ];
  }

  List<Widget> _tabsTab() {
    return <Widget>[
      _card(null, <Widget>[
        _bullet('Right-click a picket title and choose Add tab'),
        _bullet('Shift-click a tab to detach it into its own picket'),
      ]),
      _card('Settings', <Widget>[
        _cfgCheck('tabs_enabled', 'Enable creating new tabs', true),
        _cfgCheck('tabs_confirm',
            'Require confirmation before creating new tabs', true),
        _cfgCheck('tabs_mouseover', 'Switch tabs on mouseover', false),
      ]),
    ];
  }

  List<Widget> _pagesTab() {
    final enabled = _cfgBool('pages_enabled', false);
    final page = asInt(_config['page'], 0);
    return <Widget>[
      _card('Settings', <Widget>[
        _cfgCheck('pages_enabled', 'Enable pages', false),
        if (enabled) ...<Widget>[
          const SizedBox(height: 8),
          Row(
            children: <Widget>[
              Text('Page:', style: TextStyle(fontSize: 14, color: _text)),
              const SizedBox(width: 12),
              for (var p = 0; p < 2; p++)
                Padding(
                  padding: const EdgeInsets.only(right: 8),
                  child: ChoiceChip(
                    label: Text('${p + 1}'),
                    selected: page == p,
                    selectedColor: kAccent,
                    labelStyle: TextStyle(
                      color: page == p ? Colors.white : _text,
                    ),
                    onSelected: (_) => _set('page', p),
                  ),
                ),
            ],
          ),
        ],
      ]),
    ];
  }

  String _ruleLabel(Object? kind) {
    if (kind is String) {
      switch (kind) {
        case 'Folders':
          return 'Folders';
        case 'Documents':
          return 'Documents';
        case 'Images':
          return 'Images';
        case 'MusicVideo':
          return 'Music & Video';
        case 'Downloads':
          return 'Downloads';
        case 'WebLinks':
          return 'Web Links';
        case 'ProgramShortcuts':
          return 'Program Shortcuts';
        default:
          return kind;
      }
    }
    if (kind is Map && kind.isNotEmpty) {
      final entry = kind.entries.first;
      final value = entry.value;
      switch (entry.key.toString()) {
        case 'NameContains':
          return "Name contains '$value'";
        case 'NameStartsEnds':
          final pair = asList(value);
          final a = pair.isNotEmpty ? pair[0] : '';
          final b = pair.length > 1 ? pair[1] : '';
          return "Name starts '$a' / ends '$b'";
        case 'TargetContains':
          return "Target contains '$value'";
        case 'CreatedDuring':
          final pair = asList(value);
          final a = pair.isNotEmpty ? pair[0] : '';
          final b = pair.length > 1 ? pair[1] : '';
          return 'Created $a:00–$b:00';
        case 'CreatedOnDay':
          return 'Created on day $value';
        case 'SizeGreaterThan':
          return 'Size > $value bytes';
        case 'Extension':
          return '.$value files';
        default:
          return '${entry.key} $value';
      }
    }
    return 'Rule';
  }

  List<Widget> _rulesTab() {
    final rules = asList(_config['rules']).map(asJson).toList();
    void addRule() {
      final name = _ruleName.text.trim();
      final fence = _ruleFence.text.trim();
      if (name.isEmpty || fence.isEmpty) return;
      _action('addRule', <String, dynamic>{'name': name, 'fence': fence});
      _ruleName.clear();
      _ruleFence.clear();
    }

    return <Widget>[
      _card('Type-based rules', <Widget>[
        if (rules.isEmpty)
          Text('No rules yet.', style: TextStyle(fontSize: 14, color: _muted)),
        for (var i = 0; i < rules.length; i++)
          _check(
            '${_ruleLabel(rules[i]['kind'])} go to '
            '${asString(rules[i]['fence_title'])}',
            asBool(rules[i]['enabled'], true),
            (bool v) => widget.host.send(<String, dynamic>{
              'type': 'setRule',
              'index': i,
              'enabled': v,
            }),
          ),
        const SizedBox(height: 8),
        Text(
          'Rules are evaluated in order; new desktop icons are sorted '
          'immediately.',
          style: TextStyle(fontSize: 13, color: _muted),
        ),
        const SizedBox(height: 10),
        Wrap(spacing: 10, runSpacing: 8, children: <Widget>[
          _primaryButton('Apply rules now', () => _action('applyRules')),
          _button('Audit icons', () => _action('audit'),
              icon: Icons.fact_check_outlined),
        ]),
        const SizedBox(height: 8),
        Text(
          'Audit checks every desktop icon is in exactly one '
          'picket — none missing, none duplicated — and fixes '
          'what it finds.',
          style: TextStyle(fontSize: 13, color: _muted),
        ),
      ]),
      _card('Name-based rules', <Widget>[
        Row(
          children: <Widget>[
            Text('Icons whose name contains:',
                style: TextStyle(fontSize: 14, color: _text)),
            const SizedBox(width: 10),
            Expanded(child: _textField(_ruleName, 'name', onSubmitted: addRule)),
          ],
        ),
        const SizedBox(height: 10),
        Row(
          children: <Widget>[
            Text('go to picket:',
                style: TextStyle(fontSize: 14, color: _text)),
            const SizedBox(width: 10),
            Expanded(
                child: _textField(_ruleFence, 'picket title',
                    onSubmitted: addRule)),
            const SizedBox(width: 10),
            _button('Add rule', addRule),
          ],
        ),
      ]),
    ];
  }

  List<Widget> _layoutTab() {
    final backups = asList(_state['backups'])
        .map((Object? b) => b.toString())
        .toList();
    final configDir = asString(_state['configDir']);
    return <Widget>[
      _card(null, <Widget>[
        _cfgCheck('lock_all', 'Lock all pickets in place', false),
      ]),
      _card('Backups', <Widget>[
        _cfgCheck('daily_backups',
            'Maintain daily backups (most recent 7 days will be kept)', true),
        const SizedBox(height: 10),
        Wrap(
          spacing: 10,
          runSpacing: 8,
          children: <Widget>[
            _primaryButton('Import from a backup file',
                () => _action('importLatest'),
                icon: Icons.download_outlined),
            _button('Choose backup file…', () => _action('importPicker')),
            _button('Export backup…', () => _action('export'),
                icon: Icons.upload_outlined),
          ],
        ),
        if (configDir.isNotEmpty) ...<Widget>[
          const SizedBox(height: 10),
          Text('Backups: $configDir\\Backups',
              style: TextStyle(fontSize: 12, color: _muted)),
        ],
        if (backups.isNotEmpty) const SizedBox(height: 10),
        for (final name in backups)
          Padding(
            padding: const EdgeInsets.only(bottom: 8),
            child: _button(
              'Restore $name',
              () => _action('restore', <String, dynamic>{'file': name}),
              icon: Icons.restore_outlined,
            ),
          ),
        const SizedBox(height: 4),
        _button('Clear all pickets (fresh start)',
            () => _action('clearAll'),
            icon: Icons.delete_sweep_outlined),
      ]),
      _card('Group spacing & layout snapping', <Widget>[
        _cfgCheck('snap_enabled', 'Enable snapping', true),
        _cfgCheck('snap_spacing', 'Keep groups spaced', true),
        _slider('snap_spacing_px', 'Spacing', 0, 40, 12,
            (double v) => '${v.round()}px'),
        Text('pixels apart when moving',
            style: TextStyle(fontSize: 12, color: _muted)),
        _cfgCheck(
            'snap_even_multiples',
            'Keep groups sized to even multiples (1x1, 2x2, 3x2, etc) '
            'when resizing',
            false),
        _cfgCheck('snap_align_edges',
            'Keep group edges lined up when moving', true),
        Text('Disable snapping at any time by holding shift',
            style: TextStyle(fontSize: 12, color: _muted)),
      ]),
      _card('Icon spacing', <Widget>[
        _cfgCheck('icon_spacing_same',
            'Use same spacing inside and outside of picket groups', false),
      ]),
    ];
  }

  List<Widget> _aboutTab() {
    final version = asString(_state['version'], '1.3.0');
    return <Widget>[
      _card(null, <Widget>[
        Row(
          crossAxisAlignment: CrossAxisAlignment.center,
          children: <Widget>[
            const PicketIcon(size: 72),
            const SizedBox(width: 18),
            Expanded(
              child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Text(
                  'Picket',
                  style: TextStyle(
                    fontSize: 28,
                    fontWeight: FontWeight.w800,
                    color: _text,
                  ),
                ),
                Text('Version $version',
                    style: TextStyle(fontSize: 14, color: _muted)),
                Text('Free and open source, and staying that way.',
                    style: TextStyle(fontSize: 14, color: _text)),
              ],
              ),
            ),
          ],
        ),
        const SizedBox(height: 16),
        Text(
          'Updates install automatically: checked on launch and '
          'every few minutes while running, downloaded in the background, '
          'restarted right away (never mid-game — the download '
          'itself still happens in the background during a '
          'game, and only the restart waits for it to end). '
          'Buttons below are a manual fallback, never required.',
          style: TextStyle(fontSize: 12.5, color: _muted),
        ),
        if (asJson(_state['fleet'])['status'] != null) ...<Widget>[
          const SizedBox(height: 6),
          Text(
            asString(asJson(_state['fleet'])['status']),
            style: TextStyle(fontSize: 11.5, color: _muted),
          ),
        ],
        if (_state['lastChangelog'] is Map) ...<Widget>[
          const SizedBox(height: 6),
          Text(
            'Last update ${asString(asJson(_state['lastChangelog'])['tag'])}: '
            '${asString(asJson(_state['lastChangelog'])['text'])}',
            style: TextStyle(fontSize: 11.5, color: _muted),
          ),
        ],
        const SizedBox(height: 16),
        _cfgCheck('diagnostics_enabled', 'Enable diagnostics log', true),
        const SizedBox(height: 10),
        Wrap(
          spacing: 10,
          runSpacing: 8,
          children: <Widget>[
            _button(
                _updaterLocked && _updatePressed == 'checkUpdate'
                    ? 'Working…'
                    : 'Check for updates',
                () => _updaterAction('checkUpdate'),
                icon: Icons.system_update_outlined,
                enabled: !_updaterLocked),
            _button(
                _updaterLocked && _updatePressed == 'reinstall'
                    ? 'Working…'
                    : 'Reinstall / patch',
                () => _updaterAction('reinstall'),
                icon: Icons.build_outlined,
                enabled: !_updaterLocked),
            _button('Capture all sections',
                () => unawaited(_screenshotAll()),
                icon: Icons.photo_library_outlined),
            _button('Open diagnostics log',
                () => _action('openDiagnostics'),
                icon: Icons.article_outlined),
            _button('Copy log',
                () => unawaited(_copyDiagnostics()),
                icon: Icons.copy_outlined),
            _button('Save log to Downloads',
                () => _action('exportDiagnostics'),
                icon: Icons.download_outlined),
            _button('Send log',
                () => unawaited(_sendDiagnostics()),
                icon: Icons.outgoing_mail),
          ],
        ),
        if (_updaterLocked) ...<Widget>[
          const SizedBox(height: 10),
          Row(children: <Widget>[
            const SizedBox(
                width: 14,
                height: 14,
                child: CircularProgressIndicator(strokeWidth: 2)),
            const SizedBox(width: 8),
            Expanded(
                child: Text(_updaterProgress,
                    style: TextStyle(fontSize: 12.5, color: _muted))),
          ]),
          const SizedBox(height: 4),
          const LinearProgressIndicator(),
        ] else if (asString(_state['updateTerminal']).isNotEmpty) ...<Widget>[
          const SizedBox(height: 8),
          Text(
            'Updater: ${asString(_state['updateTerminal'])}',
            style: TextStyle(fontSize: 12.5, color: _muted),
          ),
        ],
        const SizedBox(height: 8),
        Text(
          'Send log opens a prefilled GitHub issue with the newest '
          'log lines for you to review and submit — nothing is '
          'sent automatically.',
          style: TextStyle(fontSize: 12.5, color: _muted),
        ),
      ]),
      _card('Donations', <Widget>[
        Text(
          'Free and open source, and staying that way. Donations are '
          'optional, any amount, none expected.',
          style: TextStyle(fontSize: 14, color: _text),
        ),
        const SizedBox(height: 12),
        Wrap(
          spacing: 10,
          runSpacing: 8,
          children: <Widget>[
            _primaryButton(
              'Venmo @Shawn-Rodis',
              () => _action('openUrl', <String, dynamic>{
                'url': 'https://venmo.com/u/Shawn-Rodis',
              }),
            ),
            _primaryButton(
              r'Cash App $ShawnRodis',
              () => _action('openUrl', <String, dynamic>{
                'url': 'https://cash.app/\$ShawnRodis',
              }),
            ),
          ],
        ),
      ]),
    ];
  }

  List<Widget> _tabContent() {
    switch (kSettingsTabs[_tab].title) {
      case 'Personalization':
        return _personalizationTab();
      case 'Folder Portals':
        return _portalsTab();
      case 'Peek':
        return _peekTab();
      case 'Hide':
        return _hideTab();
      case 'Rollup':
        return _rollupTab();
      case 'Tabs':
        return _tabsTab();
      case 'Pages':
        return _pagesTab();
      case 'Rules':
        return _rulesTab();
      case 'Layout':
        return _layoutTab();
      case 'About':
        return _aboutTab();
      default:
        return _welcomeTab();
    }
  }

  Widget _updateBanner() {
    final update = _state['update'] is Map ? asJson(_state['update']) : null;
    if (update == null || !asBool(update['offer'], false)) {
      return const SizedBox.shrink();
    }
    final phase = asString(update['phase'], 'available');
    final label = switch (phase) {
      'downloading' =>
        'Downloading update ${asString(update['tag'])} in the background',
      'staged' =>
        'Update ${asString(update['tag'])} ready - restarting when idle',
      'deferred' =>
        'Update ${asString(update['tag'])} ready - waiting for a quiet moment',
      _ => asBool(update['isNewer'], false)
          ? 'Update available: ${asString(update['tag'])}'
          : 'Patched build available',
    };
    // Pressing Update now used to look dead: all feedback went
    // to the status line below the fold at the page bottom.
    // Show progress/failure in the banner itself.
    final status = asString(_state['status']);
    final busy = _updaterLocked || asBool(update['busy'], false);
    final showStatus = status.isNotEmpty &&
        (busy ||
            status.contains('failed') ||
            status.contains('timed out') ||
            status.contains('up to date') ||
            status.contains('automatically'));
    return Container(
      margin: const EdgeInsets.only(bottom: 14),
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 12),
      decoration: BoxDecoration(
        color: kAccent.withValues(alpha: _light ? 0.14 : 0.22),
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: kAccent.withValues(alpha: 0.6)),
      ),
      child: Row(
        children: <Widget>[
          const Icon(Icons.system_update_outlined, size: 18, color: kAccent),
          const SizedBox(width: 10),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Text(
                  label,
                  style: TextStyle(
                    fontSize: 14,
                    fontWeight: FontWeight.w600,
                    color:
                        _light ? _text : const Color.fromRGBO(140, 220, 160, 1),
                  ),
                ),
                if (showStatus)
                  Padding(
                    padding: const EdgeInsets.only(top: 2),
                    child: Text(
                      status,
                      style: TextStyle(fontSize: 12, color: _muted),
                    ),
                  ),
              ],
            ),
          ),
          // Fallback only: install is automatic by default.
          // Pressing acts now (bypasses the fullscreen deferral).
          if (_updateNowLocked) ...<Widget>[
            const SizedBox(
                width: 14,
                height: 14,
                child: CircularProgressIndicator(strokeWidth: 2)),
            const SizedBox(width: 8),
          ],
          _primaryButton(
            _updateNowLocked
                ? 'Working…'
                : (phase == 'staged' || phase == 'deferred'
                    ? 'Restart now'
                    : 'Update now'),
            () => _updaterAction('updateNow'),
            enabled: !_updateNowLocked,
          ),
        ],
      ),
    );
  }

  Widget _sidebar() {
    final version = asString(_state['version']);
    return Container(
      width: 190,
      color: _sidebarBg,
      padding: const EdgeInsets.all(8),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Padding(
            padding: const EdgeInsets.fromLTRB(8, 8, 8, 14),
            child: Row(
              children: <Widget>[
                const PicketIcon(size: 30),
                const SizedBox(width: 10),
                Text(
                  'Picket',
                  style: TextStyle(
                    fontSize: 17,
                    fontWeight: FontWeight.w800,
                    color: _text,
                  ),
                ),
              ],
            ),
          ),
          Expanded(
            child: ListView.builder(
              itemCount: kSettingsTabs.length,
              itemBuilder: (BuildContext context, int i) {
                final tab = kSettingsTabs[i];
                final selected = i == _tab;
                return Padding(
                  padding: const EdgeInsets.only(bottom: 2),
                  child: InkWell(
                    onTap: () => _selectTab(i, 'sidebar'),
                    borderRadius: BorderRadius.circular(8),
                    child: Container(
                      height: 34,
                      padding: const EdgeInsets.symmetric(horizontal: 10),
                      decoration: BoxDecoration(
                        color: selected
                            ? kAccent.withValues(alpha: 0.28)
                            : Colors.transparent,
                        borderRadius: BorderRadius.circular(8),
                        border: selected
                            ? Border.all(
                                color: kAccent.withValues(alpha: 0.55))
                            : null,
                      ),
                      child: Row(
                        children: <Widget>[
                          Icon(
                            tab.icon,
                            size: 17,
                            color: selected
                                ? (_light ? kAccent : Colors.white)
                                : _muted,
                          ),
                          const SizedBox(width: 10),
                          Expanded(
                            child: Text(
                              tab.title,
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: TextStyle(
                                fontSize: 14,
                                fontWeight: selected
                                    ? FontWeight.w600
                                    : FontWeight.normal,
                                color: selected
                                    ? _text
                                    : (_light
                                        ? _muted
                                        : const Color.fromRGBO(
                                            190, 190, 200, 1)),
                              ),
                            ),
                          ),
                        ],
                      ),
                    ),
                  ),
                );
              },
            ),
          ),
          if (version.isNotEmpty)
            Padding(
              padding: const EdgeInsets.all(8),
              child: Text('v$version',
                  style: TextStyle(fontSize: 11, color: _muted)),
            ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final tab = kSettingsTabs[_tab];
    final status = asString(_state['status']);
    // Same stale-view-dpr compensation as pickets: render at
    // hostDpr/viewDpr so settings text size is physical-true.
    final viewDpr =
        ui.PlatformDispatcher.instance.views.first.devicePixelRatio;
    final hostDpr =
        asDouble(_state['dpiScale'], viewDpr).clamp(0.5, 4).toDouble();
    final scale = hostDpr / viewDpr;
    return Scaffold(
      backgroundColor: _bg,
      body: LayoutBuilder(
        builder: (context, cons) => Transform.scale(
          scale: scale,
          alignment: Alignment.topLeft,
          child: SizedBox(
            width: cons.maxWidth / scale,
            height: cons.maxHeight / scale,
            child: RepaintBoundary(
        key: _shotKey,
        child: Container(
          color: _bg,
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              _sidebar(),
              Expanded(
                child: ListView(
                  padding: const EdgeInsets.fromLTRB(24, 20, 24, 24),
                  children: <Widget>[
                    _updateBanner(),
                    Text(
                      tab.title,
                      style: TextStyle(
                        fontSize: 26,
                        fontWeight: FontWeight.w800,
                        color: _text,
                      ),
                    ),
                    const SizedBox(height: 4),
                    Text(
                      tab.description,
                      style: TextStyle(fontSize: 14, color: _muted),
                    ),
                    const SizedBox(height: 14),
                    // Mini-picket preview mockup, like the egui settings.
                    ClipRRect(
                      borderRadius: BorderRadius.circular(10),
                      child: SizedBox(
                        height: 124,
                        width: double.infinity,
                        child: CustomPaint(
                            painter: PreviewPainter(tab.title,
                                version: asString(_state['version']))),
                      ),
                    ),
                    const SizedBox(height: 16),
                    ..._tabContent(),
                    if (status.isNotEmpty)
                      Padding(
                        padding: const EdgeInsets.only(top: 4),
                        child: Text(
                          status,
                          style: TextStyle(fontSize: 13, color: _muted),
                        ),
                      ),
                  ],
                ),
              ),
            ],
          ),
        ),
            ),
          ),
        ),
      ),
    );
  }
}
