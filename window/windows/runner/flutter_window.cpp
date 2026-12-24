#include "flutter_window.h"

#include <dwmapi.h>
#include <shellapi.h>
#include <windows.h>

#include <algorithm>
#include <cctype>
#include <cstdlib>
#include <cmath>
#include <cstdint>
#include <optional>
#include <string>
#include <utility>
#include <variant>
#include <vector>

#include <flutter/standard_method_codec.h>

#include "flutter/generated_plugin_registrant.h"
#include "utils.h"

namespace {
FlutterWindow* g_zorder_self = nullptr;
void CALLBACK ForegroundChanged(HWINEVENTHOOK, DWORD, HWND, LONG, LONG,
                                DWORD, DWORD) {
  if (g_zorder_self != nullptr) {
    g_zorder_self->EnforceBottomFromForeground();
  }
}

// Snap sides, as sent to Dart in "snap"/"settle" events.
constexpr int kSideLeft = 1;
constexpr int kSideTop = 2;
constexpr int kSideRight = 4;
constexpr int kSideBottom = 8;

// Magnetic snap capture distance, in physical pixels.
constexpr long kSnapDistance = 28;
// How far past a monitor boundary the user must push before a picket that
// is stuck to that boundary lets go and crosses.
constexpr long kBoundaryResistance = 80;

constexpr long kPicketMinWidth = 220;
constexpr long kPicketMinHeight = 34;
constexpr long kSettingsMinWidth = 720;
constexpr long kSettingsMinHeight = 520;

long RectWidth(const RECT& rect) { return rect.right - rect.left; }
long RectHeight(const RECT& rect) { return rect.bottom - rect.top; }

void ShiftRect(RECT& rect, long dx, long dy) {
  rect.left += dx;
  rect.right += dx;
  rect.top += dy;
  rect.bottom += dy;
}

// True if [a1, a2) and [b1, b2) overlap, allowing |margin| of slack so
// corner snapping still engages just past a corner.
bool NearOverlap(long a1, long a2, long b1, long b2, long margin) {
  return a1 < b2 + margin && b1 < a2 + margin;
}

BOOL CALLBACK EnumMonitorsProc(HMONITOR monitor,
                               HDC /*hdc*/,
                               LPRECT /*rect*/,
                               LPARAM data) {
  auto* work_areas = reinterpret_cast<std::vector<RECT>*>(data);
  MONITORINFO info{};
  info.cbSize = sizeof(info);
  if (::GetMonitorInfoW(monitor, &info)) {
    work_areas->push_back(info.rcWork);
  }
  return TRUE;
}

std::vector<RECT> GetWorkAreas() {
  std::vector<RECT> work_areas;
  ::EnumDisplayMonitors(nullptr, nullptr, EnumMonitorsProc,
                        reinterpret_cast<LPARAM>(&work_areas));
  return work_areas;
}

struct EnumPicketsContext {
  HWND self;
  std::vector<RECT>* rects;
};

// Pickets are separate processes, so other pickets are found by window
// class name rather than by process.
BOOL CALLBACK EnumPicketsProc(HWND window, LPARAM data) {
  auto* context = reinterpret_cast<EnumPicketsContext*>(data);
  if (window == context->self || !::IsWindowVisible(window)) {
    return TRUE;
  }
  wchar_t class_name[64]{};
  if (::GetClassNameW(window, class_name, 64) == 0 ||
      std::wstring(class_name) != L"PicketWindow") {
    return TRUE;
  }
  RECT rect{};
  if (::GetWindowRect(window, &rect)) {
    context->rects->push_back(rect);
  }
  return TRUE;
}

std::vector<RECT> GetOtherPicketRects(HWND self) {
  std::vector<RECT> rects;
  EnumPicketsContext context{self, &rects};
  ::EnumWindows(EnumPicketsProc, reinterpret_cast<LPARAM>(&context));
  return rects;
}

RECT VirtualDesktopBounds() {
  const long left = ::GetSystemMetrics(SM_XVIRTUALSCREEN);
  const long top = ::GetSystemMetrics(SM_YVIRTUALSCREEN);
  const long width = ::GetSystemMetrics(SM_CXVIRTUALSCREEN);
  const long height = ::GetSystemMetrics(SM_CYVIRTUALSCREEN);
  return RECT{left, top, left + width, top + height};
}

// Keeps the whole rectangle inside the virtual desktop (it may straddle
// monitors, but never leaves all screens), preserving its size.
void ClampToVirtualDesktop(RECT& rect) {
  const RECT bounds = VirtualDesktopBounds();
  if (RectWidth(rect) >= RectWidth(bounds)) {
    ShiftRect(rect, bounds.left - rect.left, 0);
  } else if (rect.left < bounds.left) {
    ShiftRect(rect, bounds.left - rect.left, 0);
  } else if (rect.right > bounds.right) {
    ShiftRect(rect, bounds.right - rect.right, 0);
  }
  if (RectHeight(rect) >= RectHeight(bounds)) {
    ShiftRect(rect, 0, bounds.top - rect.top);
  } else if (rect.top < bounds.top) {
    ShiftRect(rect, 0, bounds.top - rect.top);
  } else if (rect.bottom > bounds.bottom) {
    ShiftRect(rect, 0, bounds.bottom - rect.bottom);
  }
}

// Shifts |rect| (size preserved) so it lies fully inside |area|. Callers
// shrink the rect first if it is larger than the area.
void ClampInsideArea(RECT& rect, const RECT& area) {
  if (rect.left < area.left) {
    ShiftRect(rect, area.left - rect.left, 0);
  } else if (rect.right > area.right) {
    ShiftRect(rect, area.right - rect.right, 0);
  }
  if (rect.top < area.top) {
    ShiftRect(rect, 0, area.top - rect.top);
  } else if (rect.bottom > area.bottom) {
    ShiftRect(rect, 0, area.bottom - rect.bottom);
  }
}

// Shifts |rect| (size preserved) fully inside the work area
// containing/nearest its centre. The loose Recycle Bin uses
// this on every placement and drag end: at 200% DPI its
// 208px height anchored by a fixed offset slid the label
// under the taskbar.
void ClampRectToNearestWorkArea(RECT& rect) {
  const std::vector<RECT> areas = GetWorkAreas();
  if (areas.empty()) return;
  const long cx = (rect.left + rect.right) / 2;
  const long cy = (rect.top + rect.bottom) / 2;
  const RECT* best = nullptr;
  long long best_dist = -1;
  for (const RECT& a : areas) {
    const long dx = std::max(std::max(a.left - cx, cx - a.right), 0L);
    const long dy = std::max(std::max(a.top - cy, cy - a.bottom), 0L);
    const long long d = 1LL * dx * dx + 1LL * dy * dy;
    if (best_dist < 0 || d < best_dist) {
      best_dist = d;
      best = &a;
    }
  }
  if (best != nullptr) ClampInsideArea(rect, *best);
}

// Snaps the loose Recycle Bin to its monitor's grid: 16
// logical px steps scaled by the window DPI, anchored at
// the default bottom-left corner (14px left margin, 16px
// bottom margin) so the default spot is exactly on-grid
// and rows stack upward from the taskbar. At the far
// edges the snap steps inward to the last grid line that
// still fits; the clamp backstop runs after this. Mirrors
// snap_bin_to_grid in the host and snapBinOffset in Dart.
void SnapBinRectToGrid(HWND hwnd, RECT& rect) {
  const std::vector<RECT> areas = GetWorkAreas();
  if (areas.empty()) return;
  const long cx = (rect.left + rect.right) / 2;
  const long cy = (rect.top + rect.bottom) / 2;
  const RECT* best = nullptr;
  long long best_dist = -1;
  for (const RECT& a : areas) {
    const long dx = std::max(std::max(a.left - cx, cx - a.right), 0L);
    const long dy = std::max(std::max(a.top - cy, cy - a.bottom), 0L);
    const long long d = 1LL * dx * dx + 1LL * dy * dy;
    if (best_dist < 0 || d < best_dist) {
      best_dist = d;
      best = &a;
    }
  }
  if (best == nullptr) return;
  const RECT& a = *best;
  const UINT dpi = hwnd != nullptr ? ::GetDpiForWindow(hwnd) : 96;
  const long step = std::max(1L, std::lround(16.0 * dpi / 96.0));
  const long w = RectWidth(rect);
  const long h = RectHeight(rect);
  const long col0 = a.left + 14;
  const long max_x = a.right - w;
  long sx;
  if (max_x < col0) {
    sx = std::max(max_x, a.left);
  } else {
    long k = std::lround(
        static_cast<double>(rect.left - col0) / step);
    k = std::clamp(k, 0L, (max_x - col0) / step);
    sx = col0 + k * step;
  }
  const long row0 = a.bottom - 16 - h;
  long sy;
  if (row0 < a.top) {
    sy = a.top;
  } else {
    long k = std::lround(
        static_cast<double>(row0 - rect.top) / step);
    k = std::clamp(k, 0L, (row0 - a.top) / step);
    sy = row0 - k * step;
  }
  ShiftRect(rect, sx - rect.left, sy - rect.top);
}

// Magnetic monitor-boundary resistance: an edge that was on one side of a
// work-area boundary in |previous| sticks to that boundary until the
// proposed rectangle pushes more than kBoundaryResistance past it. The
// proposed rectangle is derived from the cursor each WM_MOVING, so the
// push distance keeps growing while the window itself stays stuck, and
// the picket crosses once the user has clearly pushed through.
void ApplyBoundaryResistance(RECT& rect,
                             const RECT& previous,
                             const std::vector<RECT>& work_areas) {
  if (RectWidth(previous) == 0 || RectHeight(previous) == 0) {
    return;
  }
  long best_dx = 0;
  long best_dy = 0;
  auto consider_dx = [&best_dx](long dx) {
    // Most restrictive (first) boundary wins.
    if (std::abs(dx) > std::abs(best_dx)) {
      best_dx = dx;
    }
  };
  auto consider_dy = [&best_dy](long dy) {
    if (std::abs(dy) > std::abs(best_dy)) {
      best_dy = dy;
    }
  };

  for (const RECT& work : work_areas) {
    if (NearOverlap(rect.top, rect.bottom, work.top, work.bottom, 0)) {
      // Right edge crossing this work area's right boundary rightward.
      if (previous.right <= work.right && rect.right > work.right &&
          rect.right < work.right + kBoundaryResistance) {
        consider_dx(work.right - rect.right);
      }
      // Left edge crossing this work area's left boundary leftward.
      if (previous.left >= work.left && rect.left < work.left &&
          rect.left > work.left - kBoundaryResistance) {
        consider_dx(work.left - rect.left);
      }
    }
    if (NearOverlap(rect.left, rect.right, work.left, work.right, 0)) {
      // Bottom edge crossing this work area's bottom boundary downward.
      if (previous.bottom <= work.bottom && rect.bottom > work.bottom &&
          rect.bottom < work.bottom + kBoundaryResistance) {
        consider_dy(work.bottom - rect.bottom);
      }
      // Top edge crossing this work area's top boundary upward.
      if (previous.top >= work.top && rect.top < work.top &&
          rect.top > work.top - kBoundaryResistance) {
        consider_dy(work.top - rect.top);
      }
    }
  }
  ShiftRect(rect, best_dx, best_dy);
}

// Magnetic snapping for a moving picket: each axis independently takes the
// smallest shift within kSnapDistance that aligns an edge with a work-area
// edge or with another picket's edge (aligned or adjacent).
void SnapMovingRect(RECT& rect,
                    const std::vector<RECT>& work_areas,
                    const std::vector<RECT>& other_pickets) {
  long best_dx = 0;
  long best_dx_abs = kSnapDistance + 1;
  long best_dy = 0;
  long best_dy_abs = kSnapDistance + 1;
  auto consider_dx = [&](long dx) {
    if (std::abs(dx) <= kSnapDistance && std::abs(dx) < best_dx_abs) {
      best_dx = dx;
      best_dx_abs = std::abs(dx);
    }
  };
  auto consider_dy = [&](long dy) {
    if (std::abs(dy) <= kSnapDistance && std::abs(dy) < best_dy_abs) {
      best_dy = dy;
      best_dy_abs = std::abs(dy);
    }
  };

  for (const RECT& work : work_areas) {
    if (NearOverlap(rect.top, rect.bottom, work.top, work.bottom,
                    kSnapDistance)) {
      consider_dx(work.left - rect.left);
      consider_dx(work.right - rect.right);
    }
    if (NearOverlap(rect.left, rect.right, work.left, work.right,
                    kSnapDistance)) {
      consider_dy(work.top - rect.top);
      consider_dy(work.bottom - rect.bottom);
    }
  }
  for (const RECT& other : other_pickets) {
    // Edge alignment (tops line up in a row, lefts line up in a
    // column) must not require overlap on the other axis: pickets
    // side by side with a gap still align vertically. Only require
    // the picket to be reasonably near on that axis so a distant
    // picket on another monitor cannot hijack the drag.
    constexpr long kAlignProximity = 512;
    if (NearOverlap(rect.top, rect.bottom, other.top, other.bottom,
                    kAlignProximity)) {
      consider_dx(other.left - rect.left);    // align left edges
      consider_dx(other.right - rect.right);  // align right edges
    }
    if (NearOverlap(rect.left, rect.right, other.left, other.right,
                    kAlignProximity)) {
      consider_dy(other.top - rect.top);      // align top edges
      consider_dy(other.bottom - rect.bottom);// align bottom edges
    }
    // Adjacency (sit flush against it) does require overlap.
    if (NearOverlap(rect.top, rect.bottom, other.top, other.bottom,
                    kSnapDistance)) {
      consider_dx(other.right - rect.left);   // sit right of it
      consider_dx(other.left - rect.right);   // sit left of it
    }
    if (NearOverlap(rect.left, rect.right, other.left, other.right,
                    kSnapDistance)) {
      consider_dy(other.bottom - rect.top);   // sit below it
      consider_dy(other.top - rect.bottom);   // sit above it
    }
  }
  ShiftRect(rect, best_dx, best_dy);

  // No shoving: the dragged picket stops flush beside a neighbour
  // it would overlap; the neighbour never moves. Push the dragged
  // rect out along the smallest penetration, live during the drag,
  // so it slides along the neighbour's edge instead of passing
  // through or displacing it on release.
  for (int pass = 0; pass < 8; pass++) {
    bool moved = false;
    for (const RECT& other : other_pickets) {
      const long pen_x = std::min(rect.right, other.right) -
                         std::max(rect.left, other.left);
      const long pen_y = std::min(rect.bottom, other.bottom) -
                         std::max(rect.top, other.top);
      if (pen_x <= 0 || pen_y <= 0) {
        continue;
      }
      moved = true;
      if (pen_x < pen_y) {
        const long centre_x = (rect.left + rect.right) / 2;
        const long other_centre_x = (other.left + other.right) / 2;
        ShiftRect(rect,
                  centre_x <= other_centre_x ? other.left - rect.right
                                             : other.right - rect.left,
                  0);
      } else {
        const long centre_y = (rect.top + rect.bottom) / 2;
        const long other_centre_y = (other.top + other.bottom) / 2;
        ShiftRect(rect, 0,
                  centre_y <= other_centre_y ? other.top - rect.bottom
                                             : other.bottom - rect.top);
      }
    }
    if (!moved) {
      break;
    }
  }
}

// --- Undocumented acrylic backdrop (SetWindowCompositionAttribute) ---

enum AccentState {
  kAccentEnableBlurBehind = 3,
  kAccentEnableAcrylicBlurBehind = 4,
};

struct AccentPolicy {
  AccentState state;
  DWORD flags;
  DWORD gradient_color;
  DWORD animation_id;
};

struct WindowCompositionAttributeData {
  DWORD attribute;  // 19 = WCA_ACCENT_POLICY
  PVOID data;
  SIZE_T size;
};

using SetWindowCompositionAttributeFn =
    BOOL(WINAPI*)(HWND, WindowCompositionAttributeData*);

// --- Method channel argument helpers ---

const flutter::EncodableMap* AsMap(const flutter::EncodableValue* value) {
  if (value == nullptr) {
    return nullptr;
  }
  return std::get_if<flutter::EncodableMap>(value);
}

const flutter::EncodableValue* MapValue(const flutter::EncodableMap& map,
                                        const char* key) {
  const auto it = map.find(flutter::EncodableValue(std::string(key)));
  if (it == map.end()) {
    return nullptr;
  }
  return &it->second;
}

double GetDouble(const flutter::EncodableMap& map,
                 const char* key,
                 double fallback) {
  const flutter::EncodableValue* value = MapValue(map, key);
  if (value == nullptr) {
    return fallback;
  }
  if (const double* d = std::get_if<double>(value)) {
    return *d;
  }
  if (const int32_t* i = std::get_if<int32_t>(value)) {
    return static_cast<double>(*i);
  }
  if (const int64_t* i = std::get_if<int64_t>(value)) {
    return static_cast<double>(*i);
  }
  return fallback;
}

bool GetBool(const flutter::EncodableMap& map, const char* key, bool fallback) {
  const flutter::EncodableValue* value = MapValue(map, key);
  if (value == nullptr) {
    return fallback;
  }
  if (const bool* b = std::get_if<bool>(value)) {
    return *b;
  }
  return fallback;
}

std::string GetString(const flutter::EncodableMap& map, const char* key) {
  const flutter::EncodableValue* value = MapValue(map, key);
  if (value == nullptr) {
    return std::string();
  }
  if (const std::string* s = std::get_if<std::string>(value)) {
    return *s;
  }
  return std::string();
}

// Maps a Dart edge name ("left", "topRight", "bottom-left", "nw", ...) to a
// Win32 hit-test code, or 0 if unrecognized.
WPARAM HitTestForEdge(std::string edge) {
  std::string normalized;
  for (char c : edge) {
    if (c == '-' || c == '_' || c == ' ') {
      continue;
    }
    normalized.push_back(
        static_cast<char>(std::tolower(static_cast<unsigned char>(c))));
  }
  if (normalized == "left" || normalized == "l" || normalized == "w") {
    return HTLEFT;
  }
  if (normalized == "right" || normalized == "r" || normalized == "e") {
    return HTRIGHT;
  }
  if (normalized == "top" || normalized == "t" || normalized == "n") {
    return HTTOP;
  }
  if (normalized == "bottom" || normalized == "b" || normalized == "s") {
    return HTBOTTOM;
  }
  if (normalized == "topleft" || normalized == "nw") {
    return HTTOPLEFT;
  }
  if (normalized == "topright" || normalized == "ne") {
    return HTTOPRIGHT;
  }
  if (normalized == "bottomleft" || normalized == "sw") {
    return HTBOTTOMLEFT;
  }
  if (normalized == "bottomright" || normalized == "se") {
    return HTBOTTOMRIGHT;
  }
  return 0;
}

}  // namespace

namespace {

// Glass snap-ghost: translucent violet rounded rect with a bright
// border, click-through, never activates. Painted via layered
// window alpha (whole-window), DWM rounds the corners.
LRESULT CALLBACK SnapGhostProc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
  if (msg == WM_PAINT) {
    PAINTSTRUCT ps{};
    HDC dc = ::BeginPaint(hwnd, &ps);
    RECT rc{};
    ::GetClientRect(hwnd, &rc);
    HBRUSH fill = ::CreateSolidBrush(RGB(124, 92, 255));
    ::FillRect(dc, &rc, fill);
    ::DeleteObject(fill);
    HPEN pen = ::CreatePen(PS_SOLID, 3, RGB(196, 181, 253));
    HGDIOBJ old_pen = ::SelectObject(dc, pen);
    HGDIOBJ old_brush = ::SelectObject(dc, ::GetStockObject(NULL_BRUSH));
    ::RoundRect(dc, rc.left + 1, rc.top + 1, rc.right - 1, rc.bottom - 1,
                16, 16);
    ::SelectObject(dc, old_pen);
    ::SelectObject(dc, old_brush);
    ::DeleteObject(pen);
    ::EndPaint(hwnd, &ps);
    return 0;
  }
  if (msg == WM_NCHITTEST) {
    return HTTRANSPARENT;
  }
  return ::DefWindowProcW(hwnd, msg, wp, lp);
}

HWND CreateSnapGhost() {
  static bool registered = [] {
    WNDCLASSW wc{};
    wc.lpfnWndProc = SnapGhostProc;
    wc.hInstance = ::GetModuleHandleW(nullptr);
    wc.lpszClassName = L"PicketSnapGhost";
    return ::RegisterClassW(&wc) != 0;
  }();
  if (!registered) {
    return nullptr;
  }
  HWND ghost = ::CreateWindowExW(
      WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW |
          WS_EX_NOACTIVATE,
      L"PicketSnapGhost", L"", WS_POPUP, 0, 0, 10, 10, nullptr, nullptr,
      ::GetModuleHandleW(nullptr), nullptr);
  if (ghost != nullptr) {
    ::SetLayeredWindowAttributes(ghost, 0, 0, LWA_ALPHA);
    const DWORD corner = 2;  // DWMWCP_ROUND
    ::DwmSetWindowAttribute(ghost, 33, &corner, sizeof(corner));
  }
  return ghost;
}

}  // namespace

FlutterWindow::FlutterWindow(const flutter::DartProject& project,
                             WindowMode mode)
    : project_(project), mode_(mode) {
  if (mode_ != WindowMode::kSettings) {
    // Other picket processes find each other by this class name.
    window_class_name_ =
        mode_ == WindowMode::kRecycle ? L"PicketRecycleWindow"
        : (mode_ == WindowMode::kToast ? L"PicketToastWindow"
                                       : L"PicketWindow");
    window_style_ = WS_POPUP | WS_CLIPCHILDREN;
    // No taskbar button, no Alt-Tab entry.
    window_ex_style_ = WS_EX_TOOLWINDOW;
    show_no_activate_ = true;
  } else {
    window_class_name_ = L"PicketSettingsWindow";
    window_style_ = WS_OVERLAPPEDWINDOW;
    window_ex_style_ = 0;
    show_no_activate_ = false;
  }
}

FlutterWindow::~FlutterWindow() {}

bool FlutterWindow::OnCreate() {
  if (!Win32Window::OnCreate()) {
    return false;
  }

  const RECT frame = GetClientArea();
  flutter_controller_ = std::make_unique<flutter::FlutterViewController>(
      frame.right - frame.left, frame.bottom - frame.top, project_);

  // Ensure that basic setup of the controller was successful.
  if (!flutter_controller_->engine() || !flutter_controller_->view()) {
    return false;
  }
  RegisterPlugins(flutter_controller_->engine());
  SetChildContent(flutter_controller_->view()->GetNativeWindow());

  // Accept files dropped from Explorer. The drop lands on this top-level
  // window even though the Flutter view covers the client area, the same
  // way an MFC frame receives drops over its view.
  ::DragAcceptFiles(GetHandle(), TRUE);
  // Allow the drop messages through UIPI if Explorer runs at a different
  // integrity level. 0x0049 is WM_COPYGLOBALDATA.
  ::ChangeWindowMessageFilterEx(GetHandle(), WM_DROPFILES, MSGFLT_ALLOW,
                                nullptr);
  ::ChangeWindowMessageFilterEx(GetHandle(), WM_COPYDATA, MSGFLT_ALLOW,
                                nullptr);
  ::ChangeWindowMessageFilterEx(GetHandle(), 0x0049, MSGFLT_ALLOW, nullptr);

  if (mode_ == WindowMode::kPicket || mode_ == WindowMode::kToast) {
    ApplyPicketBackdrop();
  } else if (mode_ == WindowMode::kRecycle) {
    // Transparent desktop-icon window: extend the DWM frame so
    // the Flutter surface alpha shows the wallpaper through,
    // with no acrylic panel behind the icon.
    const MARGINS margins{-1, -1, -1, -1};
    ::DwmExtendFrameIntoClientArea(GetHandle(), &margins);
  }

  // Register the channel before the first frame so Dart can set the real
  // geometry immediately on startup.
  SetupMethodChannel();
  if (mode_ != WindowMode::kSettings) {
    ::SetTimer(GetHandle(), 0x5A4F, 700, nullptr);
    // Clicking another window should never be needed to get it
    // above a picket: the moment anything takes the foreground,
    // an idle picket drops back under it.
    g_zorder_self = this;
    foreground_hook_ = ::SetWinEventHook(
        EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, nullptr,
        ForegroundChanged, 0, 0, WINEVENT_OUTOFCONTEXT);
  }

  flutter_controller_->engine()->SetNextFrameCallback([&]() {
    this->Show();
  });

  // Flutter can complete the first frame before the "show window" callback
  // is registered. The following call ensures a frame is pending to ensure
  // the window is shown. It is a no-op if the first frame hasn't completed
  // yet.
  flutter_controller_->ForceRedraw();

  return true;
}

void FlutterWindow::OnDestroy() {
  if (GetHandle() != nullptr) ::KillTimer(GetHandle(), 0x5A4F);
  if (foreground_hook_ != nullptr) {
    ::UnhookWinEvent(static_cast<HWINEVENTHOOK>(foreground_hook_));
    foreground_hook_ = nullptr;
  }
  if (g_zorder_self == this) g_zorder_self = nullptr;
  if (snap_ghost_ != nullptr) {
    ::DestroyWindow(snap_ghost_);
    snap_ghost_ = nullptr;
  }
  channel_.reset();
  if (flutter_controller_) {
    flutter_controller_ = nullptr;
  }

  Win32Window::OnDestroy();
}

void FlutterWindow::ApplyPicketBackdrop() {
  HWND hwnd = GetHandle();
  if (hwnd == nullptr) {
    return;
  }

  // Extend the DWM frame over the whole client area so the backdrop fills
  // the frameless window.
  const MARGINS margins{-1, -1, -1, -1};
  ::DwmExtendFrameIntoClientArea(hwnd, &margins);

  // Windows 11 rounded corners (DWMWA_WINDOW_CORNER_PREFERENCE=33,
  // DWMWCP_ROUND=2). No-op on Windows 10.
  const DWORD corner_preference = 2;
  ::DwmSetWindowAttribute(hwnd, 33, &corner_preference,
                          sizeof(corner_preference));

  auto set_composition_attribute =
      reinterpret_cast<SetWindowCompositionAttributeFn>(::GetProcAddress(
          ::GetModuleHandleW(L"user32.dll"),
          "SetWindowCompositionAttribute"));
  if (set_composition_attribute == nullptr) {
    return;
  }

  AccentPolicy policy{};
  policy.state = kAccentEnableAcrylicBlurBehind;
  policy.flags = 0;
  // Frosted near-black tint, ABGR. Alpha 0x73 (45%): at 0xCC the
  // acrylic read as solid black and no wallpaper ghosted through.
  policy.gradient_color = static_cast<DWORD>(0x730A0A0Eu);
  policy.animation_id = 0;

  WindowCompositionAttributeData data{};
  data.attribute = 19;  // WCA_ACCENT_POLICY
  data.data = &policy;
  data.size = sizeof(policy);

  if (!set_composition_attribute(hwnd, &data)) {
    // Older Windows without acrylic: plain blur behind.
    policy.state = kAccentEnableBlurBehind;
    set_composition_attribute(hwnd, &data);
  }
}

void FlutterWindow::ApplyRevealRegion() {
  HWND hwnd = GetHandle();
  if (hwnd == nullptr || mode_ != WindowMode::kPicket) {
    return;
  }
  if (reveal_h_ <= 0) {
    ::SetWindowRgn(hwnd, nullptr, TRUE);
    return;
  }
  RECT rect{};
  ::GetWindowRect(hwnd, &rect);
  const long w = rect.right - rect.left;
  const long win_h = rect.bottom - rect.top;
  const long h = std::min(reveal_h_, win_h);
  HRGN region = ::CreateRoundRectRgn(0, 0, w + 1, h + 1,
                                     reveal_radius_ * 2,
                                     reveal_radius_ * 2);
  if (region != nullptr && !::SetWindowRgn(hwnd, region, FALSE)) {
    ::DeleteObject(region);
  }
}


void FlutterWindow::SendZOrder(const char* event, const char* reason) {
  if (!channel_) return;
  flutter::EncodableMap arguments;
  arguments[flutter::EncodableValue(std::string("event"))] =
      flutter::EncodableValue(std::string(event));
  arguments[flutter::EncodableValue(std::string("reason"))] =
      flutter::EncodableValue(std::string(reason));
  arguments[flutter::EncodableValue(std::string("peek"))] =
      flutter::EncodableValue(peek_);
  arguments[flutter::EncodableValue(std::string("raised"))] =
      flutter::EncodableValue(raised_);
  channel_->InvokeMethod(
      "zOrder",
      std::make_unique<flutter::EncodableValue>(std::move(arguments)));
}

// A picket must never sit above a normal window at rest. Geometry
// calls already pass HWND_BOTTOM, but a click/activation, a stuck
// peek, or a window opened/restored around it could leave a rolled
// titlebar floating over app windows with nothing to send it back
// (seen over Utility Closet via Parsec). This runs on a timer and
// on deactivation: if any visible normal window below us overlaps
// us, we are wrongly above it -- drop to the bottom and log it.
void FlutterWindow::EnforceBottom(const char* reason) {
  HWND hwnd = GetHandle();
  if (hwnd == nullptr || mode_ == WindowMode::kSettings || peek_ ||
      raised_ || in_size_move_ || !::IsWindowVisible(hwnd)) {
    return;
  }
  const LONG_PTR ex = ::GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
  RECT mine{};
  if (!::GetWindowRect(hwnd, &mine)) return;
  bool above_normal = false;
  for (HWND below = ::GetWindow(hwnd, GW_HWNDNEXT); below != nullptr;
       below = ::GetWindow(below, GW_HWNDNEXT)) {
    if (!::IsWindowVisible(below) || ::IsIconic(below)) continue;
    wchar_t cls[64]{};
    ::GetClassNameW(below, cls, 64);
    const std::wstring name(cls);
    if (name == L"PicketWindow" || name == L"PicketRecycleWindow" ||
        name == L"Progman" || name == L"WorkerW" ||
        name == L"Shell_TrayWnd" || name == L"Shell_SecondaryTrayWnd") {
      continue;
    }
    RECT other{};
    RECT overlap{};
    if (::GetWindowRect(below, &other) &&
        ::IntersectRect(&overlap, &mine, &other)) {
      above_normal = true;
      break;
    }
  }
  if (!above_normal && !(ex & WS_EX_TOPMOST)) return;
  // HWND_BOTTOM also clears topmost.
  ::SetWindowPos(hwnd, HWND_BOTTOM, 0, 0, 0, 0,
                 SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
  SendZOrder("z-rebottom", reason);
}

void FlutterWindow::SetupMethodChannel() {
  channel_ =
      std::make_unique<flutter::MethodChannel<flutter::EncodableValue>>(
          flutter_controller_->engine()->messenger(), "picket/window",
          &flutter::StandardMethodCodec::GetInstance());

  channel_->SetMethodCallHandler(
      [this](const flutter::MethodCall<flutter::EncodableValue>& call,
             std::unique_ptr<flutter::MethodResult<flutter::EncodableValue>>
                 result) {
        const std::string& method = call.method_name();
        const flutter::EncodableMap* arguments = AsMap(call.arguments());
        HWND hwnd = GetHandle();

        if (method == "startDrag") {
          if (mode_ == WindowMode::kRecycle) {
            // The bin answers after the modal drag with its
            // settled (grid-snapped) rect so Dart can have
            // the host persist the spot.
            if (!locked_ && hwnd != nullptr) {
              ::ReleaseCapture();
              ::SetWindowPos(hwnd, HWND_TOP, 0, 0, 0, 0,
                             SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
              ::SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION, 0);
              EnforceBottom("drag-end");
            }
            RECT rect{};
            if (hwnd != nullptr) ::GetWindowRect(hwnd, &rect);
            result->Success(flutter::EncodableValue(
                flutter::EncodableMap{
                    {flutter::EncodableValue("x"),
                     flutter::EncodableValue(
                         static_cast<double>(rect.left))},
                    {flutter::EncodableValue("y"),
                     flutter::EncodableValue(
                         static_cast<double>(rect.top))},
                }));
          } else {
            // Answer before entering the modal move loop so the Dart future
            // does not wait for the whole drag.
            result->Success();
            if (!locked_ && hwnd != nullptr) {
              ::ReleaseCapture();
              ::SetWindowPos(hwnd, HWND_TOP, 0, 0, 0, 0,
                             SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
              ::SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION, 0);
              EnforceBottom("drag-end");
            }
          }
        } else if (method == "startResize") {
          const std::string edge =
              arguments ? GetString(*arguments, "edge") : std::string();
          // Locked = position pinned, but bottom pull handle
          // (height-only) stays live.
          if (locked_ && edge != "bottom") {
            result->Success();
            return;
          }
          const WPARAM hit_test = HitTestForEdge(edge);
          if (hit_test == 0) {
            result->Error("bad_edge", "Unknown resize edge: " + edge);
            return;
          }
          result->Success();
          if (hwnd != nullptr) {
            ::ReleaseCapture();
            ::SetWindowPos(hwnd, HWND_TOP, 0, 0, 0, 0,
                           SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            ::SendMessageW(hwnd, WM_NCLBUTTONDOWN, hit_test, 0);
            EnforceBottom("resize-end");
          }
        } else if (method == "setGeometry") {
          if (arguments != nullptr && hwnd != nullptr) {
            const int x = static_cast<int>(
                std::lround(GetDouble(*arguments, "x", 0)));
            const int y = static_cast<int>(
                std::lround(GetDouble(*arguments, "y", 0)));
            const int width = std::max(
                1, static_cast<int>(std::lround(GetDouble(*arguments, "w", 0))));
            const int height = std::max(
                1, static_cast<int>(std::lround(GetDouble(*arguments, "h", 0))));
            UINT flags = SWP_NOACTIVATE;
            // x/y of -1: resize in place (DPI change on a
            // user-dragged bin must not yank it back).
            if (x < 0 && y < 0) flags |= SWP_NOMOVE;
            int place_x = x;
            int place_y = y;
            if (mode_ == WindowMode::kRecycle) {
              // Backstop clamp: whatever Dart/host computed,
              // the bin window ends fully inside a work area.
              // Resize-in-place clamps at the current position
              // (minimal move only if it now overflows).
              RECT target{};
              if (x < 0 && y < 0) {
                ::GetWindowRect(hwnd, &target);
                target.right = target.left + width;
                target.bottom = target.top + height;
              } else {
                target = RECT{x, y, x + width, y + height};
              }
              SnapBinRectToGrid(hwnd, target);
              ClampRectToNearestWorkArea(target);
              place_x = target.left;
              place_y = target.top;
              flags &= ~static_cast<UINT>(SWP_NOMOVE);
            }
            HWND insert_after = nullptr;
            if (mode_ != WindowMode::kSettings && !peek_ && !raised_) {
              insert_after = HWND_BOTTOM;
            } else {
              flags |= SWP_NOZORDER;
            }
            RECT before{};
            ::GetWindowRect(hwnd, &before);
            ::SetWindowPos(hwnd, insert_after, place_x, place_y,
                           width, height, flags);
            // Keep the rounded region glued to the new size: a
            // stale region (or none) leaves square acrylic
            // corners / a pill blob behind the titlebar.
            if (reveal_h_ > 0) {
              if (reveal_h_ >= (before.bottom - before.top) - 1) {
                reveal_h_ = height;
              }
              ApplyRevealRegion();
            }
          }
          result->Success();
        } else if (method == "setRevealHeight" ||
                   method == "setGeometryReveal") {
          // Clip-reveal for rollup animation: a rounded window
          // region eases over the full-height window. No resize,
          // so the Flutter surface never stretches or relayouts.
          // h/reveal <= 0 clears the region.
          // setGeometryReveal moves/resizes AND sets the region
          // in one handler: separate calls let an unclipped
          // full-height frame present between them (the visible
          // stage at the start/end of the animation).
          if (hwnd != nullptr && arguments != nullptr) {
            if (method == "setGeometryReveal") {
              const int x = static_cast<int>(
                  std::lround(GetDouble(*arguments, "x", 0)));
              const int y = static_cast<int>(
                  std::lround(GetDouble(*arguments, "y", 0)));
              const int width = std::max(
                  1, static_cast<int>(std::lround(
                      GetDouble(*arguments, "w", 0))));
              const int height = std::max(
                  1, static_cast<int>(std::lround(
                      GetDouble(*arguments, "h", 0))));
              UINT flags = SWP_NOACTIVATE;
              HWND insert_after = nullptr;
              if (mode_ != WindowMode::kSettings && !peek_ && !raised_) {
                insert_after = HWND_BOTTOM;
              } else {
                flags |= SWP_NOZORDER;
              }
              ::SetWindowPos(hwnd, insert_after, x, y, width,
                             height, flags);
            }
            const long h = static_cast<long>(std::lround(GetDouble(
                *arguments,
                method == "setGeometryReveal" ? "reveal" : "h", 0)));
            reveal_h_ = h;
            reveal_radius_ = std::max(0, static_cast<int>(std::lround(
                GetDouble(*arguments, "radius", reveal_radius_))));
            // No forced redraw per animation frame: the surface
            // is already painted, DWM just re-clips it.
            ApplyRevealRegion();
            if (method == "setGeometryReveal") {
              // Final frame of expand/collapse: force one clean
              // repaint so no stale menu/surface remnant (the
              // empty pill behind the titlebar) survives close.
              ::RedrawWindow(hwnd, nullptr, nullptr,
                             RDW_INVALIDATE | RDW_ERASE | RDW_FRAME |
                                 RDW_ALLCHILDREN);
              if (flutter_controller_) {
                flutter_controller_->ForceRedraw();
              }
            }
          }
          result->Success();
        } else if (method == "refreshDpi") {
          // Flutter can keep the secondary monitor's DPR
          // (1.75) after wake while this window is back on
          // the 100% primary. Re-send WM_DPICHANGED with the
          // window's real DPI so the engine recomputes its
          // pixel ratio, then reassert frame/child size.
          if (hwnd != nullptr) {
            const UINT dpi = ::GetDpiForWindow(hwnd);
            RECT rect{};
            ::GetWindowRect(hwnd, &rect);
            synthetic_dpi_ = true;
            ::SendMessageW(hwnd, WM_DPICHANGED,
                           (static_cast<WPARAM>(dpi) << 16) | dpi,
                           reinterpret_cast<LPARAM>(&rect));
            synthetic_dpi_ = false;
            ::SetWindowPos(hwnd, nullptr, rect.left, rect.top,
                           RectWidth(rect), RectHeight(rect),
                           SWP_NOZORDER | SWP_NOACTIVATE |
                               SWP_FRAMECHANGED);
            const RECT client = GetClientArea();
            HWND child = flutter_controller_
                ? flutter_controller_->view()->GetNativeWindow()
                : nullptr;
            if (child != nullptr) {
              ::MoveWindow(child, client.left, client.top,
                           RectWidth(client), RectHeight(client),
                           TRUE);
            }
          }
          if (flutter_controller_) {
            flutter_controller_->ForceRedraw();
          }
          result->Success();
        } else if (method == "forceRedraw") {
          // Clean repaint on demand: clears stale surface
          // remnants (empty pill in the title bar after a
          // menu/picket close) when no fresh frame follows.
          if (hwnd != nullptr) {
            ::RedrawWindow(hwnd, nullptr, nullptr,
                           RDW_INVALIDATE | RDW_ERASE | RDW_FRAME |
                               RDW_ALLCHILDREN);
          }
          if (flutter_controller_) {
            flutter_controller_->ForceRedraw();
          }
          result->Success();
        } else if (method == "setPeek") {
          peek_ = arguments ? GetBool(*arguments, "peek", false) : false;
          if (mode_ == WindowMode::kPicket && hwnd != nullptr) {
            ::SetWindowPos(hwnd, peek_ ? HWND_TOPMOST : HWND_BOTTOM, 0, 0,
                           0, 0,
                           SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
          }
          SendZOrder(peek_ ? "z-peek-on" : "z-peek-off", "dart");
          result->Success();
        } else if (method == "setRaised") {
          const bool raised =
              arguments ? GetBool(*arguments, "raised", false) : false;
          if (raised != raised_) {
            raised_ = raised;
            if (mode_ == WindowMode::kPicket && hwnd != nullptr &&
                !peek_) {
              ::SetWindowPos(hwnd, raised_ ? HWND_TOP : HWND_BOTTOM,
                             0, 0, 0, 0,
                             SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            SendZOrder(raised_ ? "z-raise" : "z-lower", "dart");
          }
          result->Success();
        } else if (method == "setLocked") {
          locked_ =
              arguments ? GetBool(*arguments, "locked", false) : false;
          result->Success();
        } else if (method == "close") {
          result->Success();
          if (hwnd != nullptr) {
            ::PostMessageW(hwnd, WM_CLOSE, 0, 0);
          }
        } else {
          result->NotImplemented();
        }
      });
}

void FlutterWindow::SendGeometry() {
  if (!channel_) {
    return;
  }
  RECT rect{};
  if (!::GetWindowRect(GetHandle(), &rect)) {
    return;
  }
  flutter::EncodableMap arguments;
  arguments[flutter::EncodableValue(std::string("x"))] =
      flutter::EncodableValue(static_cast<double>(rect.left));
  arguments[flutter::EncodableValue(std::string("y"))] =
      flutter::EncodableValue(static_cast<double>(rect.top));
  arguments[flutter::EncodableValue(std::string("w"))] =
      flutter::EncodableValue(static_cast<double>(RectWidth(rect)));
  arguments[flutter::EncodableValue(std::string("h"))] =
      flutter::EncodableValue(static_cast<double>(RectHeight(rect)));
  channel_->InvokeMethod(
      "geometry",
      std::make_unique<flutter::EncodableValue>(std::move(arguments)));
}

void FlutterWindow::SendSnap(int sides, const RECT& rect) {
  snapped_sides_ = sides;
  last_sent_snap_ = sides;
  if (!channel_) {
    return;
  }
  flutter::EncodableMap arguments;
  arguments[flutter::EncodableValue(std::string("sides"))] =
      flutter::EncodableValue(static_cast<int32_t>(sides));
  arguments[flutter::EncodableValue(std::string("x"))] =
      flutter::EncodableValue(static_cast<double>(rect.left));
  arguments[flutter::EncodableValue(std::string("y"))] =
      flutter::EncodableValue(static_cast<double>(rect.top));
  arguments[flutter::EncodableValue(std::string("w"))] =
      flutter::EncodableValue(static_cast<double>(RectWidth(rect)));
  arguments[flutter::EncodableValue(std::string("h"))] =
      flutter::EncodableValue(static_cast<double>(RectHeight(rect)));
  arguments[flutter::EncodableValue(std::string("dpi"))] =
      flutter::EncodableValue(static_cast<int32_t>(
          GetHandle() ? ::GetDpiForWindow(GetHandle()) : 0));
  channel_->InvokeMethod(
      "snap",
      std::make_unique<flutter::EncodableValue>(std::move(arguments)));
}

void FlutterWindow::SendSettle(int sides, const RECT& rect) {
  if (!channel_) {
    return;
  }
  flutter::EncodableMap arguments;
  arguments[flutter::EncodableValue(std::string("sides"))] =
      flutter::EncodableValue(static_cast<int32_t>(sides));
  arguments[flutter::EncodableValue(std::string("x"))] =
      flutter::EncodableValue(static_cast<double>(rect.left));
  arguments[flutter::EncodableValue(std::string("y"))] =
      flutter::EncodableValue(static_cast<double>(rect.top));
  arguments[flutter::EncodableValue(std::string("w"))] =
      flutter::EncodableValue(static_cast<double>(RectWidth(rect)));
  arguments[flutter::EncodableValue(std::string("h"))] =
      flutter::EncodableValue(static_cast<double>(RectHeight(rect)));
  arguments[flutter::EncodableValue(std::string("dpi"))] =
      flutter::EncodableValue(static_cast<int32_t>(
          GetHandle() ? ::GetDpiForWindow(GetHandle()) : 0));
  channel_->InvokeMethod(
      "settle",
      std::make_unique<flutter::EncodableValue>(std::move(arguments)));
}

void FlutterWindow::SendDisplayChange(const char* reason) {
  if (!channel_) return;
  RECT rect{};
  ::GetWindowRect(GetHandle(), &rect);
  flutter::EncodableMap arguments;
  arguments[flutter::EncodableValue(std::string("reason"))] =
      flutter::EncodableValue(std::string(reason));
  arguments[flutter::EncodableValue(std::string("dpi"))] =
      flutter::EncodableValue(static_cast<int32_t>(
          GetHandle() ? ::GetDpiForWindow(GetHandle()) : 0));
  arguments[flutter::EncodableValue(std::string("x"))] =
      flutter::EncodableValue(static_cast<double>(rect.left));
  arguments[flutter::EncodableValue(std::string("y"))] =
      flutter::EncodableValue(static_cast<double>(rect.top));
  arguments[flutter::EncodableValue(std::string("w"))] =
      flutter::EncodableValue(static_cast<double>(RectWidth(rect)));
  arguments[flutter::EncodableValue(std::string("h"))] =
      flutter::EncodableValue(static_cast<double>(RectHeight(rect)));
  channel_->InvokeMethod(
      "displayChanged",
      std::make_unique<flutter::EncodableValue>(std::move(arguments)));
  if (flutter_controller_) flutter_controller_->ForceRedraw();
}

int FlutterWindow::ComputeSnappedSides(
    const RECT& rect,
    const std::vector<RECT>& work_areas,
    const std::vector<RECT>& other_pickets) const {
  int sides = 0;
  for (const RECT& work : work_areas) {
    if (NearOverlap(rect.top, rect.bottom, work.top, work.bottom, 0)) {
      if (rect.left == work.left) {
        sides |= kSideLeft;
      }
      if (rect.right == work.right) {
        sides |= kSideRight;
      }
    }
    if (NearOverlap(rect.left, rect.right, work.left, work.right, 0)) {
      if (rect.top == work.top) {
        sides |= kSideTop;
      }
      if (rect.bottom == work.bottom) {
        sides |= kSideBottom;
      }
    }
  }
  for (const RECT& other : other_pickets) {
    // Alignment glow matches SnapMovingRect: aligned edges glow even
    // when the pickets do not overlap on the other axis (a row of
    // pickets with aligned tops), within the same proximity.
    constexpr long kAlignProximity = 512;
    if (NearOverlap(rect.top, rect.bottom, other.top, other.bottom,
                    kAlignProximity)) {
      if (rect.left == other.left) {
        sides |= kSideLeft;
      }
      if (rect.right == other.right) {
        sides |= kSideRight;
      }
    }
    if (NearOverlap(rect.left, rect.right, other.left, other.right,
                    kAlignProximity)) {
      if (rect.top == other.top) {
        sides |= kSideTop;
      }
      if (rect.bottom == other.bottom) {
        sides |= kSideBottom;
      }
    }
    if (NearOverlap(rect.top, rect.bottom, other.top, other.bottom, 0)) {
      if (rect.left == other.right) {
        sides |= kSideLeft;
      }
      if (rect.right == other.left) {
        sides |= kSideRight;
      }
    }
    if (NearOverlap(rect.left, rect.right, other.left, other.right, 0)) {
      if (rect.top == other.bottom) {
        sides |= kSideTop;
      }
      if (rect.bottom == other.top) {
        sides |= kSideBottom;
      }
    }
  }
  return sides;
}

int FlutterWindow::ComputeSnappedSides(const RECT& rect) const {
  return ComputeSnappedSides(rect, GetWorkAreas(),
                             GetOtherPicketRects(GetHandle()));
}

void FlutterWindow::UpdateSnapGhost(const RECT& target, bool show) {
  if (!show) {
    HideSnapGhost();
    return;
  }
  if (snap_ghost_ == nullptr) {
    snap_ghost_ = CreateSnapGhost();
    if (snap_ghost_ == nullptr) {
      return;
    }
    snap_ghost_rect_ = target;
    snap_ghost_alpha_ = 0;
  }
  // Animate: ease the ghost rect toward the snap target and fade
  // in, both stepped on each WM_MOVING (vsync-paced by the drag).
  auto ease = [](long from, long to) {
    return from + static_cast<long>((to - from) * 0.45);
  };
  snap_ghost_rect_.left = ease(snap_ghost_rect_.left, target.left);
  snap_ghost_rect_.top = ease(snap_ghost_rect_.top, target.top);
  snap_ghost_rect_.right = ease(snap_ghost_rect_.right, target.right);
  snap_ghost_rect_.bottom = ease(snap_ghost_rect_.bottom, target.bottom);
  if (std::abs(snap_ghost_rect_.left - target.left) <= 1) {
    snap_ghost_rect_ = target;
  }
  snap_ghost_alpha_ = std::min(110, snap_ghost_alpha_ + 28);
  ::SetLayeredWindowAttributes(snap_ghost_, 0,
                               static_cast<BYTE>(snap_ghost_alpha_),
                               LWA_ALPHA);
  ::SetWindowPos(snap_ghost_, HWND_TOPMOST, snap_ghost_rect_.left,
                 snap_ghost_rect_.top, RectWidth(snap_ghost_rect_),
                 RectHeight(snap_ghost_rect_),
                 SWP_NOACTIVATE | SWP_SHOWWINDOW);
  ::InvalidateRect(snap_ghost_, nullptr, TRUE);
}

void FlutterWindow::HideSnapGhost() {
  if (snap_ghost_ != nullptr) {
    ::ShowWindow(snap_ghost_, SW_HIDE);
    snap_ghost_alpha_ = 0;
  }
}

void FlutterWindow::HandleMoving(RECT* rect) {
  if (locked_) {
    ::GetWindowRect(GetHandle(), rect);
    return;
  }

  const bool shift_held = (::GetKeyState(VK_SHIFT) & 0x8000) != 0;
  int sides = 0;
  if (!shift_held) {
    const std::vector<RECT> work_areas = GetWorkAreas();
    const std::vector<RECT> other_pickets =
        GetOtherPicketRects(GetHandle());
    ApplyBoundaryResistance(*rect, last_move_rect_, work_areas);
    SnapMovingRect(*rect, work_areas, other_pickets);
    ClampToVirtualDesktop(*rect);
    sides = ComputeSnappedSides(*rect, work_areas, other_pickets);
  } else {
    // Shift bypasses all magnetism; the picket still cannot leave the
    // virtual desktop entirely.
    ClampToVirtualDesktop(*rect);
  }

  last_move_rect_ = *rect;
  // Glass ghost at the exact snapped size/position while dragging.
  UpdateSnapGhost(*rect, sides != 0);
  if (sides != last_sent_snap_) {
    SendSnap(sides, *rect);
  } else {
    snapped_sides_ = sides;
  }
}

void FlutterWindow::HandleSizing(WPARAM edge, RECT* rect) {
  if (locked_) {
    // Bottom pull handle only: pin left/right/top, let
    // the bottom edge move.
    RECT cur{};
    ::GetWindowRect(GetHandle(), &cur);
    if (edge != WMSZ_BOTTOM) {
      *rect = cur;
      return;
    }
    rect->left = cur.left;
    rect->right = cur.right;
    rect->top = cur.top;
    if (rect->bottom < cur.top + 1) rect->bottom = cur.top + 1;
    return;
  }

  const bool sizing_left =
      edge == WMSZ_LEFT || edge == WMSZ_TOPLEFT || edge == WMSZ_BOTTOMLEFT;
  const bool sizing_right =
      edge == WMSZ_RIGHT || edge == WMSZ_TOPRIGHT || edge == WMSZ_BOTTOMRIGHT;
  const bool sizing_top =
      edge == WMSZ_TOP || edge == WMSZ_TOPLEFT || edge == WMSZ_TOPRIGHT;
  const bool sizing_bottom = edge == WMSZ_BOTTOM || edge == WMSZ_BOTTOMLEFT ||
                             edge == WMSZ_BOTTOMRIGHT;

  if (mode_ == WindowMode::kPicket) {
    // Snap the edge being dragged to a work-area edge within reach.
    for (const RECT& work : GetWorkAreas()) {
      if (NearOverlap(rect->top, rect->bottom, work.top, work.bottom,
                      kSnapDistance)) {
        if (sizing_left &&
            std::abs(rect->left - work.left) <= kSnapDistance) {
          rect->left = work.left;
        }
        if (sizing_right &&
            std::abs(rect->right - work.right) <= kSnapDistance) {
          rect->right = work.right;
        }
      }
      if (NearOverlap(rect->left, rect->right, work.left, work.right,
                      kSnapDistance)) {
        if (sizing_top && std::abs(rect->top - work.top) <= kSnapDistance) {
          rect->top = work.top;
        }
        if (sizing_bottom &&
            std::abs(rect->bottom - work.bottom) <= kSnapDistance) {
          rect->bottom = work.bottom;
        }
      }
    }

    // Snap the dragged edge to a neighbouring picket's edge too:
    // align with its far/near edge on either axis, same proximity
    // rule as moving.
    if ((::GetKeyState(VK_SHIFT) & 0x8000) == 0) {
      constexpr long kAlignProximity = 512;
      for (const RECT& other : GetOtherPicketRects(GetHandle())) {
        if (NearOverlap(rect->top, rect->bottom, other.top, other.bottom,
                        kAlignProximity)) {
          if (sizing_left) {
            if (std::abs(rect->left - other.left) <= kSnapDistance) {
              rect->left = other.left;
            } else if (std::abs(rect->left - other.right) <=
                       kSnapDistance) {
              rect->left = other.right;
            }
          }
          if (sizing_right) {
            if (std::abs(rect->right - other.right) <= kSnapDistance) {
              rect->right = other.right;
            } else if (std::abs(rect->right - other.left) <=
                       kSnapDistance) {
              rect->right = other.left;
            }
          }
        }
        if (NearOverlap(rect->left, rect->right, other.left, other.right,
                        kAlignProximity)) {
          if (sizing_top) {
            if (std::abs(rect->top - other.top) <= kSnapDistance) {
              rect->top = other.top;
            } else if (std::abs(rect->top - other.bottom) <=
                       kSnapDistance) {
              rect->top = other.bottom;
            }
          }
          if (sizing_bottom) {
            if (std::abs(rect->bottom - other.bottom) <= kSnapDistance) {
              rect->bottom = other.bottom;
            } else if (std::abs(rect->bottom - other.top) <=
                       kSnapDistance) {
              rect->bottom = other.top;
            }
          }
        }
      }
    }

    // Never size past the virtual desktop.
    const RECT bounds = VirtualDesktopBounds();
    rect->left = std::max(rect->left, bounds.left);
    rect->right = std::min(rect->right, bounds.right);
    rect->top = std::max(rect->top, bounds.top);
    rect->bottom = std::min(rect->bottom, bounds.bottom);
  }

  const long min_width = mode_ == WindowMode::kSettings
                             ? kSettingsMinWidth
                             : (mode_ == WindowMode::kRecycle ? 64
                                                              : kPicketMinWidth);
  const long min_height = mode_ == WindowMode::kSettings
                              ? kSettingsMinHeight
                              : (mode_ == WindowMode::kRecycle
                                     ? 80
                                     : kPicketMinHeight);
  if (RectWidth(*rect) < min_width) {
    if (sizing_left) {
      rect->left = rect->right - min_width;
    } else {
      rect->right = rect->left + min_width;
    }
  }
  if (RectHeight(*rect) < min_height) {
    if (sizing_top) {
      rect->top = rect->bottom - min_height;
    } else {
      rect->bottom = rect->top + min_height;
    }
  }

  last_move_rect_ = *rect;
  if (mode_ == WindowMode::kPicket) {
    const int sides = ComputeSnappedSides(*rect);
    UpdateSnapGhost(*rect, sides != 0);
    if (sides != last_sent_snap_) {
      SendSnap(sides, *rect);
    } else {
      snapped_sides_ = sides;
    }
  }
}

void FlutterWindow::HandleExitSizeMove() {
  in_size_move_ = false;
  HideSnapGhost();

  if (mode_ == WindowMode::kRecycle) {
    // Drag end: snap to the monitor's grid, then settle
    // fully inside its work area as a backstop.
    HWND hwnd = GetHandle();
    RECT rect{};
    if (hwnd != nullptr && ::GetWindowRect(hwnd, &rect)) {
      const RECT original = rect;
      SnapBinRectToGrid(hwnd, rect);
      ClampRectToNearestWorkArea(rect);
      if (rect.left != original.left || rect.top != original.top) {
        ::SetWindowPos(hwnd, HWND_BOTTOM, rect.left, rect.top,
                       RectWidth(rect), RectHeight(rect),
                       SWP_NOACTIVATE);
      }
    }
  }

  if (mode_ == WindowMode::kPicket && !locked_) {
    HWND hwnd = GetHandle();
    RECT rect{};
    if (::GetWindowRect(hwnd, &rect)) {
      const RECT original = rect;

      // Settle fully inside the work area nearest the picket's centre.
      const POINT centre{(rect.left + rect.right) / 2,
                         (rect.top + rect.bottom) / 2};
      HMONITOR monitor =
          ::MonitorFromPoint(centre, MONITOR_DEFAULTTONEAREST);
      MONITORINFO info{};
      info.cbSize = sizeof(info);
      RECT work = VirtualDesktopBounds();
      if (monitor != nullptr && ::GetMonitorInfoW(monitor, &info)) {
        work = info.rcWork;
      }
      if (RectWidth(rect) > RectWidth(work)) {
        rect.right = rect.left + RectWidth(work);
      }
      if (RectHeight(rect) > RectHeight(work)) {
        rect.bottom = rect.top + RectHeight(work);
      }
      ClampInsideArea(rect, work);

      // Push out of any picket it overlaps, along the axis of least
      // penetration, re-clamping after each push. The host runs the same
      // resolution; doing it here makes the settle instant.
      const std::vector<RECT> other_pickets = GetOtherPicketRects(hwnd);
      for (int pass = 0; pass < 8; pass++) {
        bool pushed = false;
        for (const RECT& other : other_pickets) {
          const long overlap_x =
              std::min(rect.right, other.right) -
              std::max(rect.left, other.left);
          const long overlap_y =
              std::min(rect.bottom, other.bottom) -
              std::max(rect.top, other.top);
          if (overlap_x <= 0 || overlap_y <= 0) {
            continue;
          }
          if (overlap_x < overlap_y) {
            const long centre_x = (rect.left + rect.right) / 2;
            const long other_centre_x = (other.left + other.right) / 2;
            if (centre_x <= other_centre_x) {
              ShiftRect(rect, other.left - rect.right, 0);
            } else {
              ShiftRect(rect, other.right - rect.left, 0);
            }
          } else {
            const long centre_y = (rect.top + rect.bottom) / 2;
            const long other_centre_y = (other.top + other.bottom) / 2;
            if (centre_y <= other_centre_y) {
              ShiftRect(rect, 0, other.top - rect.bottom);
            } else {
              ShiftRect(rect, 0, other.bottom - rect.top);
            }
          }
          ClampInsideArea(rect, work);
          pushed = true;
          break;
        }
        if (!pushed) {
          break;
        }
      }

      if (rect.left != original.left || rect.top != original.top ||
          rect.right != original.right || rect.bottom != original.bottom) {
        UINT flags = SWP_NOACTIVATE;
        HWND insert_after = HWND_BOTTOM;
        if (peek_) {
          flags |= SWP_NOZORDER;
          insert_after = nullptr;
        }
        ::SetWindowPos(hwnd, insert_after, rect.left, rect.top,
                       RectWidth(rect), RectHeight(rect), flags);
      }
      last_move_rect_ = rect;

      const int sides = ComputeSnappedSides(rect);
      if (sides != last_sent_snap_) {
        SendSnap(sides, rect);
      } else {
        snapped_sides_ = sides;
      }
      if (sides != 0) {
        SendSettle(sides, rect);
      }
    }
  }

  SendGeometry();
}

LRESULT FlutterWindow::MessageHandler(HWND hwnd,
                                      UINT const message,
                                      WPARAM const wparam,
                                      LPARAM const lparam) noexcept {
  switch (message) {
    case WM_TIMER:
      if (wparam == 0x5A4F) {
        EnforceBottom("timer");
        return 0;
      }
      break;
    case WM_ACTIVATE:
      if (LOWORD(wparam) == WA_INACTIVE) {
        EnforceBottom("deactivate");
      }
      break;
    case WM_WINDOWPOSCHANGING: {
      // Pickets live at the bottom of the z-order unless peeking,
      // hover-expanded/menu (raised_), or mid drag/resize.
      if (mode_ != WindowMode::kSettings && !peek_ && !raised_ &&
          !in_size_move_) {
        auto* pos = reinterpret_cast<WINDOWPOS*>(lparam);
        if (pos != nullptr) {
          pos->hwndInsertAfter = HWND_BOTTOM;
          pos->flags &= ~static_cast<UINT>(SWP_NOZORDER);
        }
      }
      break;
    }

    case WM_GETMINMAXINFO: {
      auto* info = reinterpret_cast<MINMAXINFO*>(lparam);
      if (info != nullptr) {
        info->ptMinTrackSize.x = static_cast<LONG>(
            mode_ == WindowMode::kSettings
                ? kSettingsMinWidth
                : (mode_ == WindowMode::kRecycle ? 64 : kPicketMinWidth));
        info->ptMinTrackSize.y = static_cast<LONG>(
            mode_ == WindowMode::kSettings
                ? kSettingsMinHeight
                : (mode_ == WindowMode::kRecycle ? 80 : kPicketMinHeight));
      }
      return 0;
    }

    case WM_ENTERSIZEMOVE:
      in_size_move_ = true;
      ::GetWindowRect(hwnd, &last_move_rect_);
      return 0;

    case WM_EXITSIZEMOVE:
      HandleExitSizeMove();
      return 0;

    case WM_MOVING:
      if (mode_ == WindowMode::kPicket) {
        HandleMoving(reinterpret_cast<RECT*>(lparam));
        return TRUE;
      }
      break;

    case WM_SIZING:
      HandleSizing(wparam, reinterpret_cast<RECT*>(lparam));
      return TRUE;

    case WM_DROPFILES: {
      HDROP drop = reinterpret_cast<HDROP>(wparam);
      const UINT count =
          ::DragQueryFileW(drop, 0xFFFFFFFFu, nullptr, 0);
      flutter::EncodableList files;
      for (UINT i = 0; i < count; i++) {
        const UINT length = ::DragQueryFileW(drop, i, nullptr, 0);
        std::wstring path(static_cast<size_t>(length) + 1, L'\0');
        ::DragQueryFileW(drop, i, path.data(), length + 1);
        path.resize(length);
        files.push_back(
            flutter::EncodableValue(Utf8FromUtf16(path.c_str())));
      }
      ::DragFinish(drop);
      if (channel_) {
        flutter::EncodableMap arguments;
        arguments[flutter::EncodableValue(std::string("files"))] =
            flutter::EncodableValue(std::move(files));
        channel_->InvokeMethod(
            "dropped",
            std::make_unique<flutter::EncodableValue>(
                std::move(arguments)));
      }
      return 0;
    }

    case WM_DWMCOMPOSITIONCHANGED:
      if (mode_ == WindowMode::kPicket) {
        ApplyPicketBackdrop();
      }
      break;

    case WM_DPICHANGED: {
      // Per-monitor V2: lparam is the suggested rect. Settings
      // takes it; picket geometry is host-owned physical px,
      // so Dart reasserts it instead (applying the suggested
      // 175% rect, or ignoring the message entirely, left
      // Flutter at a stale DPR and the UI blown up on wake).
      // Fall through so the Flutter engine updates its DPR.
      if (mode_ == WindowMode::kSettings && lparam != 0) {
        const RECT* suggested = reinterpret_cast<const RECT*>(lparam);
        ::SetWindowPos(hwnd, nullptr, suggested->left, suggested->top,
                       RectWidth(*suggested), RectHeight(*suggested),
                       SWP_NOZORDER | SWP_NOACTIVATE);
      }
      if (!synthetic_dpi_) SendDisplayChange("dpi-changed");
      break;
    }

    case WM_DISPLAYCHANGE:
      SendDisplayChange("display-change");
      break;

    case WM_POWERBROADCAST:
      if (wparam == PBT_APMRESUMEAUTOMATIC ||
          wparam == PBT_APMRESUMESUSPEND) {
        SendDisplayChange("resume");
      }
      break;

    case WM_FONTCHANGE:
      if (flutter_controller_) {
        flutter_controller_->engine()->ReloadSystemFonts();
      }
      break;
  }

  // Give Flutter, including plugins, an opportunity to handle window
  // messages.
  if (flutter_controller_) {
    std::optional<LRESULT> result =
        flutter_controller_->HandleTopLevelWindowProc(hwnd, message, wparam,
                                                      lparam);
    if (result) {
      return *result;
    }
  }

  return Win32Window::MessageHandler(hwnd, message, wparam, lparam);
}
