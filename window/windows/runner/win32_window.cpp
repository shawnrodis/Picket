#include "win32_window.h"

#include <dwmapi.h>

#include "resource.h"

namespace {

/// Window attribute that enables dark mode. Defined here because older
/// Windows SDKs may not declare it.
#ifndef DWMWA_USE_IMMERSIVE_DARK_MODE
#define DWMWA_USE_IMMERSIVE_DARK_MODE 20
#endif

bool ShouldUseDarkMode() {
  HKEY key = nullptr;
  if (::RegOpenKeyExW(
          HKEY_CURRENT_USER,
          L"Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
          0, KEY_READ, &key) != ERROR_SUCCESS) {
    return false;
  }
  DWORD value = 1;
  DWORD value_size = sizeof(value);
  DWORD type = 0;
  const LSTATUS status = ::RegQueryValueExW(
      key, L"AppsUseLightTheme", nullptr, &type,
      reinterpret_cast<LPBYTE>(&value), &value_size);
  ::RegCloseKey(key);
  if (status != ERROR_SUCCESS || type != REG_DWORD) {
    return false;
  }
  return value == 0;
}

void UpdateTheme(HWND window) {
  const BOOL dark_mode = ShouldUseDarkMode() ? TRUE : FALSE;
  ::DwmSetWindowAttribute(window, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark_mode,
                          sizeof(dark_mode));
}

}  // namespace

Win32Window::Win32Window() {}

Win32Window::~Win32Window() { Destroy(); }

bool Win32Window::Create(const std::wstring& title,
                         const Point& origin,
                         const Size& size) {
  Destroy();

  HINSTANCE instance = ::GetModuleHandleW(nullptr);

  WNDCLASSW window_class{};
  window_class.hCursor = ::LoadCursorW(nullptr, IDC_ARROW);
  window_class.lpszClassName = window_class_name_.c_str();
  window_class.style = CS_HREDRAW | CS_VREDRAW;
  window_class.cbClsExtra = 0;
  window_class.cbWndExtra = 0;
  window_class.hInstance = instance;
  window_class.hIcon =
      ::LoadIconW(instance, MAKEINTRESOURCEW(IDI_APP_ICON));
  window_class.hbrBackground = nullptr;
  window_class.lpszMenuName = nullptr;
  window_class.lpfnWndProc = Win32Window::WndProc;
  if (::RegisterClassW(&window_class) == 0 &&
      ::GetLastError() != ERROR_CLASS_ALREADY_EXISTS) {
    return false;
  }

  // |size| is the client size; expand it by the frame insets for the chosen
  // style (zero for a frameless WS_POPUP picket).
  RECT frame{static_cast<LONG>(origin.x), static_cast<LONG>(origin.y),
             static_cast<LONG>(origin.x + size.width),
             static_cast<LONG>(origin.y + size.height)};
  ::AdjustWindowRectEx(&frame, window_style_, FALSE, window_ex_style_);

  window_handle_ = ::CreateWindowExW(
      window_ex_style_, window_class_name_.c_str(), title.c_str(),
      window_style_, frame.left, frame.top, frame.right - frame.left,
      frame.bottom - frame.top, nullptr, nullptr, instance, this);
  if (window_handle_ == nullptr) {
    return false;
  }

  UpdateTheme(window_handle_);

  if (!OnCreate()) {
    Destroy();
    return false;
  }
  return true;
}

bool Win32Window::Show() {
  const BOOL was_visible =
      ::ShowWindow(window_handle_,
                   show_no_activate_ ? SW_SHOWNOACTIVATE : SW_SHOWNORMAL);
  if (!show_no_activate_) {
    ::SetForegroundWindow(window_handle_);
  }
  return was_visible != FALSE;
}

void Win32Window::Destroy() {
  if (window_handle_ != nullptr) {
    ::DestroyWindow(window_handle_);
    window_handle_ = nullptr;
  }
  if (!window_class_name_.empty()) {
    ::UnregisterClassW(window_class_name_.c_str(), nullptr);
  }
}

void Win32Window::SetChildContent(HWND content) {
  child_content_ = content;
  ::SetParent(content, window_handle_);
  const RECT frame = GetClientArea();
  ::MoveWindow(content, frame.left, frame.top, frame.right - frame.left,
               frame.bottom - frame.top, TRUE);
  ::SetFocus(child_content_);
}

RECT Win32Window::GetClientArea() {
  RECT rect{0, 0, 0, 0};
  if (window_handle_ != nullptr) {
    ::GetClientRect(window_handle_, &rect);
  }
  return rect;
}

bool Win32Window::OnCreate() { return true; }

void Win32Window::OnDestroy() {}

LRESULT Win32Window::MessageHandler(HWND window,
                                    UINT const message,
                                    WPARAM const wparam,
                                    LPARAM const lparam) noexcept {
  switch (message) {
    case WM_DESTROY:
      OnDestroy();
      window_handle_ = nullptr;
      child_content_ = nullptr;
      if (quit_on_close_) {
        ::PostQuitMessage(0);
      }
      return 0;

    case WM_SIZE:
      if (child_content_ != nullptr) {
        const RECT rect = GetClientArea();
        ::MoveWindow(child_content_, rect.left, rect.top,
                     rect.right - rect.left, rect.bottom - rect.top, TRUE);
      }
      return 0;

    case WM_ACTIVATE:
      if (child_content_ != nullptr && LOWORD(wparam) != WA_INACTIVE) {
        ::SetFocus(child_content_);
      }
      return 0;

    case WM_SETTINGCHANGE:
      if (lparam != 0 &&
          std::wstring(reinterpret_cast<const wchar_t*>(lparam)) ==
              L"ImmersiveColorSet") {
        UpdateTheme(window);
      }
      break;
  }

  return ::DefWindowProcW(window, message, wparam, lparam);
}

// static
Win32Window* Win32Window::GetThisFromHandle(HWND const window) noexcept {
  return reinterpret_cast<Win32Window*>(
      ::GetWindowLongPtrW(window, GWLP_USERDATA));
}

// static
LRESULT CALLBACK Win32Window::WndProc(HWND const window,
                                      UINT const message,
                                      WPARAM const wparam,
                                      LPARAM const lparam) noexcept {
  if (message == WM_NCCREATE) {
    auto* window_struct = reinterpret_cast<CREATESTRUCTW*>(lparam);
    ::SetWindowLongPtrW(
        window, GWLP_USERDATA,
        reinterpret_cast<LONG_PTR>(window_struct->lpCreateParams));
    auto* that = static_cast<Win32Window*>(window_struct->lpCreateParams);
    that->window_handle_ = window;
  } else if (Win32Window* that = GetThisFromHandle(window)) {
    return that->MessageHandler(window, message, wparam, lparam);
  }

  return ::DefWindowProcW(window, message, wparam, lparam);
}
