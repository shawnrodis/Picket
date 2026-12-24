#ifndef RUNNER_FLUTTER_WINDOW_H_
#define RUNNER_FLUTTER_WINDOW_H_

#include <flutter/dart_project.h>
#include <flutter/encodable_value.h>
#include <flutter/flutter_view_controller.h>
#include <flutter/method_channel.h>

#include <memory>
#include <vector>

#include "win32_window.h"

// One process hosts one window, in one of two modes (see --mode in main.cpp).
enum class WindowMode {
  // Frameless, always-on-bottom desktop picket (WS_POPUP + WS_EX_TOOLWINDOW).
  kPicket,
  // Normal overlapped settings window.
  kSettings,
  // Loose Recycle Bin desktop icon (frameless, transparent).
  kRecycle,
  // Changelog toast after an auto-update (frameless, raised).
  kToast,
};

// A window that does nothing but host a Flutter view, plus the thin Win32
// layer Picket needs around that view: the "picket/window" method channel,
// always-on-bottom z-order for pickets, magnetic snapping while dragging,
// and Explorer file drops. The window itself stays a bog-standard Flutter
// window; all input goes to the Flutter view as usual.
class FlutterWindow : public Win32Window {
 public:
  FlutterWindow(const flutter::DartProject& project, WindowMode mode);
  virtual ~FlutterWindow();
  void EnforceBottomFromForeground() { EnforceBottom("foreground"); }

 protected:
  // Win32Window overrides.
  bool OnCreate() override;
  void OnDestroy() override;
  LRESULT MessageHandler(HWND window,
                         UINT const message,
                         WPARAM const wparam,
                         LPARAM const lparam) noexcept override;

 private:

  void SetupMethodChannel();
  void ApplyPicketBackdrop();
  // Re-apply the rounded reveal region at the current window size.
  void ApplyRevealRegion();

  // Native -> Dart channel events.
  void SendGeometry();
  void SendSnap(int sides, const RECT& rect);
  void SendSettle(int sides, const RECT& rect);
  void SendDisplayChange(const char* reason);
  // Z-order: pickets sit at the very bottom unless peek, hover-
  // expanded, menu open, or being dragged (raised_ from Dart).
  void EnforceBottom(const char* reason);
  void SendZOrder(const char* event, const char* reason);

  // Drag/resize behaviour (picket mode unless noted).
  void HandleMoving(RECT* rect);
  // Windows 11-style glass ghost preview of the snap target.
  void UpdateSnapGhost(const RECT& target, bool show);
  void HideSnapGhost();
  void HandleSizing(WPARAM edge, RECT* rect);
  void HandleExitSizeMove();
  int ComputeSnappedSides(const RECT& rect,
                          const std::vector<RECT>& work_areas,
                          const std::vector<RECT>& other_pickets) const;
  int ComputeSnappedSides(const RECT& rect) const;

  // The project to run.
  flutter::DartProject project_;

  WindowMode mode_;

  // The Flutter instance hosted by this window. Declared before channel_ so
  // the channel is torn down first.
  std::unique_ptr<flutter::FlutterViewController> flutter_controller_;

  std::unique_ptr<flutter::MethodChannel<flutter::EncodableValue>> channel_;

  // Locked pickets cannot be dragged or resized by the user (the host can
  // still move them with setGeometry).
  bool locked_ = false;
  // Peek temporarily raises a picket above other windows.
  bool peek_ = false;
  // Dart-reported temporary raise (hover expand/menu/drag).
  bool raised_ = false;
  void* foreground_hook_ = nullptr;
  bool in_size_move_ = false;
  bool synthetic_dpi_ = false;
  // Snap sides (L=1, T=2, R=4, B=8) as of the last snap event / settle.
  int snapped_sides_ = 0;
  int last_sent_snap_ = -1;
  // Last rectangle applied during the current drag, for boundary resistance.
  RECT last_move_rect_{0, 0, 0, 0};
  HWND snap_ghost_ = nullptr;
  RECT snap_ghost_rect_{0, 0, 0, 0};
  int snap_ghost_alpha_ = 0;
  // Current clip-reveal height/radius (physical px). Kept after
  // the animation ends, matching the final window size: clearing
  // the region on collapse left the square acrylic backdrop
  // corners peeking out behind the rounded titlebar as an empty
  // pill/blob. 0 = no region (settings/recycle windows).
  long reveal_h_ = 0;
  int reveal_radius_ = 18;
};

#endif  // RUNNER_FLUTTER_WINDOW_H_
