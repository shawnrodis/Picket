#include <shobjidl.h>

#include <flutter/dart_project.h>
#include <flutter/flutter_view_controller.h>
#include <windows.h>

#include <cctype>
#include <cstdlib>
#include <string>
#include <utility>
#include <vector>

#include "flutter_window.h"
#include "utils.h"

// Force the high-performance (discrete) GPU on hybrid systems:
// NVIDIA Optimus and AMD PowerXpress check these exports. Without
// them a picket process can land on the integrated GPU — or worse,
// a software rasterizer — and scrolling pays for it.
extern "C" {
__declspec(dllexport) DWORD NvOptimusEnablement = 1;
__declspec(dllexport) int AmdPowerXpressRequestHighPerformance = 1;
}

namespace {

std::string ToLower(std::string value) {
  for (char& c : value) {
    c = static_cast<char>(std::tolower(static_cast<unsigned char>(c)));
  }
  return value;
}

// The host launches one process per window:
//   picket_window.exe --mode=picket    (one per picket)
//   picket_window.exe --mode=settings  (the settings window)
// "--mode picket" is also accepted. With no mode, default to the settings
// window so a bare launch shows a normal, closable window.
WindowMode ParseMode(const std::vector<std::string>& arguments) {
  for (size_t i = 0; i < arguments.size(); i++) {
    const std::string argument = ToLower(arguments[i]);
    std::string value;
    if (argument.rfind("--mode=", 0) == 0) {
      value = argument.substr(7);
    } else if (argument == "--mode" && i + 1 < arguments.size()) {
      value = ToLower(arguments[i + 1]);
    } else {
      continue;
    }
    if (value == "picket") {
      return WindowMode::kPicket;
    }
    if (value == "settings") {
      return WindowMode::kSettings;
    }
    if (value == "recycle") {
      return WindowMode::kRecycle;
    }
    if (value == "toast") {
      return WindowMode::kToast;
    }
  }
  return WindowMode::kSettings;
}

}  // namespace

int APIENTRY wWinMain(_In_ HINSTANCE instance,
                      _In_opt_ HINSTANCE prev,
                      _In_ wchar_t* command_line,
                      _In_ int show_command) {
  // No console, ever: picket/settings windows are GUI-only and a
  // console popping in/out next to them reads as a bug. (The
  // stock Flutter runner attaches/creates one here.)

  // Initialize COM, so that it is available for use in the library and/or
  // plugins.
  ::CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);

  // Same AppUserModelID as the host, so the taskbar button carries
  // the host's jump list (Settings / Show-hide / Quit).
  ::SetCurrentProcessExplicitAppUserModelID(L"ShawnRodis.Picket");

  flutter::DartProject project(L"data");
  // Impeller hardware raster, pinned on: it has no software
  // fallback path, so frames are GPU-rasterized or not at all.
  // (Default since Flutter 3.47; explicit so an SDK default flip
  // can never silently put pickets back on Skia/software.)
  project.set_impeller_switch(flutter::ImpellerSwitch::Enabled);

  std::vector<std::string> command_line_arguments =
      GetCommandLineArguments();
  const WindowMode mode = ParseMode(command_line_arguments);

  project.set_dart_entrypoint_arguments(std::move(command_line_arguments));

  FlutterWindow window(project, mode);
  const Win32Window::Point origin(100, 100);
  const Win32Window::Size size =
      mode == WindowMode::kPicket
          ? Win32Window::Size(520, 34)
          : (mode == WindowMode::kRecycle ? Win32Window::Size(84, 104)
             : (mode == WindowMode::kToast ? Win32Window::Size(400, 170)
                                           : Win32Window::Size(980, 680)));
  const std::wstring title = mode == WindowMode::kPicket
                                 ? L"Picket"
                                 : (mode == WindowMode::kRecycle
                                        ? L"Recycle Bin"
                                        : (mode == WindowMode::kToast
                                               ? L"Picket"
                                               : L"Picket Settings"));
  if (!window.Create(title, origin, size)) {
    return EXIT_FAILURE;
  }
  window.SetQuitOnClose(true);

  ::MSG msg;
  while (::GetMessageW(&msg, nullptr, 0, 0)) {
    ::TranslateMessage(&msg);
    ::DispatchMessageW(&msg);
  }

  ::CoUninitialize();
  return EXIT_SUCCESS;
}
