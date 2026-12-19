#ifndef RUNNER_WIN32_WINDOW_H_
#define RUNNER_WIN32_WINDOW_H_

#include <windows.h>

#include <string>

// A class abstraction for a Win32 window. Intended to be inherited from by
// classes that wish to specialize with custom rendering and input handling.
//
// This is the stock Flutter Windows template window, with three creation
// parameters (window class name, style, extended style) left settable by
// subclasses before Create() so Picket can create either a normal overlapped
// settings window or a frameless tool window for a picket. Everything else
// about the window is bog-standard Win32.
class Win32Window {
 public:
  struct Point {
    unsigned int x;
    unsigned int y;
    Point(unsigned int x, unsigned int y) : x(x), y(y) {}
  };

  struct Size {
    unsigned int width;
    unsigned int height;
    Size(unsigned int width, unsigned int height)
        : width(width), height(height) {}
  };

  Win32Window();
  virtual ~Win32Window();

  // Creates a Win32 window with |title| at |origin| with |size|. |size| is the
  // client-area size in physical pixels.
  bool Create(const std::wstring& title, const Point& origin, const Size& size);

  // Show the current window. Returns true if the window was previously
  // visible.
  bool Show();

  // Release OS resources associated with window.
  void Destroy();

  // Sets the contents of the window to |content|.
  void SetChildContent(HWND content);

  RECT GetClientArea();

  HWND GetHandle() const { return window_handle_; }

  // If true, closing this window will quit the application.
  void SetQuitOnClose(bool quit_on_close) { quit_on_close_ = quit_on_close; }

  // Window procedure for the window. Override in subclasses to handle
  // messages; unhandled messages should be passed to the base class.
  virtual LRESULT MessageHandler(HWND window,
                                 UINT const message,
                                 WPARAM const wparam,
                                 LPARAM const lparam) noexcept;

 protected:
  // Called after the window is created, before it is shown.
  virtual bool OnCreate();

  // Called when the window is being destroyed.
  virtual void OnDestroy();

  // Creation parameters. Subclasses set these before calling Create().
  // The defaults describe a standard overlapped application window.
  std::wstring window_class_name_ = L"FLUTTER_RUNNER_WIN32_WINDOW";
  DWORD window_style_ = WS_OVERLAPPEDWINDOW;
  DWORD window_ex_style_ = 0;
  // Pickets are shown without stealing activation from the user's app.
  bool show_no_activate_ = false;

 private:
  static LRESULT CALLBACK WndProc(HWND const window,
                                  UINT const message,
                                  WPARAM const wparam,
                                  LPARAM const lparam) noexcept;

  static Win32Window* GetThisFromHandle(HWND const window) noexcept;

  HWND window_handle_ = nullptr;
  bool quit_on_close_ = false;
  HWND child_content_ = nullptr;
};

#endif  // RUNNER_WIN32_WINDOW_H_
