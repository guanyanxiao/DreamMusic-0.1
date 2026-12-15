using System.Diagnostics;
using System.Runtime.InteropServices;
using DreamMusic.Core;

namespace DreamMusic.Desktop;

internal sealed class WindowsWindowInputController : IWindowInputController
{
    private const int GwlpWndProc = -4;
    private const int GwlExStyle = -20;
    private const uint WmNcHitTest = 0x0084;
    private const int HtTransparent = -1;
    private const int HtClient = 1;
    private const uint WmHotKey = 0x0312;
    private const int LockToggleHotKeyId = 0x4D4C;
    private const uint ModAlt = 0x0001;
    private const uint ModControl = 0x0002;
    private const uint ModNoRepeat = 0x4000;
    private const uint VkL = 0x4C;
    private const long WsExTransparent = 0x00000020;
    private const long WsExLayered = 0x00080000;
    private const long WsExNoActivate = 0x08000000;
    private const uint SwpNoSize = 0x0001;
    private const uint SwpNoMove = 0x0002;
    private const uint SwpNoZOrder = 0x0004;
    private const uint SwpNoActivate = 0x0010;
    private const uint SwpFrameChanged = 0x0020;

    private readonly Dictionary<nint, WindowHook> _windowHooks = new();
    private readonly Dictionary<nint, nint> _originalStyles = new();

    public bool TrySetHitTestCallback(
        nint nativeWindowHandle,
        Func<double, double, bool> isClientHitTest)
    {
        if (!OperatingSystem.IsWindows() ||
            nativeWindowHandle == 0 ||
            isClientHitTest == null)
            return false;

        if (!TryInstallWindowHook(nativeWindowHandle, isClientHitTest, out var hook))
            return false;

        hook.IsClientHitTest = isClientHitTest;
        return true;
    }

    public bool TryRegisterHotKey(
        nint nativeWindowHandle,
        int id,
        uint modifiers,
        uint virtualKey,
        Action callback)
    {
        if (!OperatingSystem.IsWindows() ||
            nativeWindowHandle == 0 ||
            callback == null ||
            !TryInstallWindowHook(nativeWindowHandle, null, out var hook))
            return false;

        if (hook.HotKeyCallbacks.ContainsKey(id))
        {
            hook.HotKeyCallbacks[id] = callback;
            return true;
        }

        Marshal.SetLastPInvokeError(0);
        if (!RegisterHotKey(
                nativeWindowHandle,
                id,
                modifiers | ModNoRepeat,
                virtualKey))
        {
            Trace.TraceError(
                "Could not register global hotkey {0}. Win32 error: {1}",
                id,
                Marshal.GetLastPInvokeError());
            return false;
        }

        hook.HotKeyCallbacks.Add(id, callback);
        return true;
    }

    public bool TryRegisterLockToggleHotKey(nint nativeWindowHandle, Action callback)
    {
        return TryRegisterHotKey(
            nativeWindowHandle,
            LockToggleHotKeyId,
            ModAlt | ModControl,
            VkL,
            callback);
    }

    private bool TryInstallWindowHook(
        nint nativeWindowHandle,
        Func<double, double, bool>? isClientHitTest,
        out WindowHook hook)
    {
        if (_windowHooks.TryGetValue(nativeWindowHandle, out hook!))
            return true;

        WindowHook? newHook = null;
        WindowProcDelegate windowProc = (handle, message, wParam, lParam) =>
            WindowProc(newHook!, handle, message, wParam, lParam);
        newHook = new WindowHook(isClientHitTest, windowProc);

        Marshal.SetLastPInvokeError(0);
        nint previousWindowProc = SetWindowLongPtr(
            nativeWindowHandle,
            GwlpWndProc,
            Marshal.GetFunctionPointerForDelegate(windowProc));
        int error = Marshal.GetLastPInvokeError();
        if (previousWindowProc == 0)
        {
            Trace.TraceError(
                "Could not subclass native window procedure. Win32 error: {0}",
                error);
            hook = null!;
            return false;
        }

        newHook.PreviousWindowProc = previousWindowProc;
        hook = newHook;
        _windowHooks.Add(nativeWindowHandle, hook);
        return true;
    }

    public bool TrySetClickThrough(nint nativeWindowHandle, bool enabled)
    {
        if (!OperatingSystem.IsWindows() || nativeWindowHandle == 0)
            return false;
        if (!enabled && !_originalStyles.ContainsKey(nativeWindowHandle))
            return true;

        Marshal.SetLastPInvokeError(0);
        nint currentStyle = GetWindowLongPtr(nativeWindowHandle, GwlExStyle);
        int getError = Marshal.GetLastPInvokeError();
        if (currentStyle == 0 && getError != 0)
        {
            Trace.TraceError("Could not read click-through window style. Win32 error: {0}", getError);
            return false;
        }

        if (!_originalStyles.TryGetValue(nativeWindowHandle, out nint originalStyle))
        {
            if (!enabled)
                return true;

            originalStyle = currentStyle;
            _originalStyles.Add(nativeWindowHandle, originalStyle);
        }

        nint newStyle = enabled
            ? new nint(originalStyle.ToInt64() |
                       WsExLayered |
                       WsExTransparent |
                       WsExNoActivate)
            : originalStyle;
        if (newStyle == currentStyle)
            return true;

        Marshal.SetLastPInvokeError(0);
        nint previousStyle = SetWindowLongPtr(nativeWindowHandle, GwlExStyle, newStyle);
        int setError = Marshal.GetLastPInvokeError();
        if (previousStyle == 0 && setError != 0)
        {
            Trace.TraceError("Could not change click-through window style. Win32 error: {0}", setError);
            return false;
        }

        if (SetWindowPos(nativeWindowHandle))
            return true;

        int positionError = Marshal.GetLastPInvokeError();
        Trace.TraceError(
            "Could not refresh click-through window style. Win32 error: {0}",
            positionError);
        RestoreExtendedStyle(nativeWindowHandle, previousStyle);
        return false;
    }

    public bool TrySetLocked(nint nativeWindowHandle, bool locked) =>
        TrySetClickThrough(nativeWindowHandle, locked);

    public void ReleaseWindow(nint nativeWindowHandle)
    {
        TrySetLocked(nativeWindowHandle, false);

        if (!_windowHooks.Remove(nativeWindowHandle, out var hook))
        {
            _originalStyles.Remove(nativeWindowHandle);
            return;
        }

        foreach (int id in hook.HotKeyCallbacks.Keys)
        {
            if (!UnregisterHotKey(nativeWindowHandle, id))
                Trace.TraceError(
                    "Could not unregister hotkey {0}. Win32 error: {1}",
                    id,
                    Marshal.GetLastPInvokeError());
        }

        Marshal.SetLastPInvokeError(0);
        nint previousWindowProc = SetWindowLongPtr(
            nativeWindowHandle,
            GwlpWndProc,
            hook.PreviousWindowProc);
        int error = Marshal.GetLastPInvokeError();
        if (previousWindowProc == 0 && error != 0)
        {
            Trace.TraceError(
                "Could not restore lyric overlay window procedure. Win32 error: {0}",
                error);
        }

        _originalStyles.Remove(nativeWindowHandle);
    }

    private static nint WindowProc(
        WindowHook hook,
        nint nativeWindowHandle,
        uint message,
        nint wParam,
        nint lParam)
    {
        if (message == WmHotKey &&
            hook.HotKeyCallbacks.TryGetValue(wParam.ToInt32(), out var callback))
        {
            try
            {
                callback();
            }
            catch (Exception exception)
            {
                Trace.TraceError("Global hotkey callback failed: {0}", exception);
            }

            return 0;
        }

        if (message != WmNcHitTest || hook.IsClientHitTest == null)
            return CallWindowProcW(
                hook.PreviousWindowProc,
                nativeWindowHandle,
                message,
                wParam,
                lParam);

        if (!TryScreenPointToDip(nativeWindowHandle, lParam, out double x, out double y))
            return new nint(HtTransparent);

        try
        {
            return new nint(
                hook.IsClientHitTest(x, y) ? HtClient : HtTransparent);
        }
        catch (Exception exception)
        {
            Trace.TraceError("Lyric overlay hit test failed: {0}", exception);
            return new nint(HtTransparent);
        }
    }

    private static bool TryScreenPointToDip(
        nint nativeWindowHandle,
        nint lParam,
        out double x,
        out double y)
    {
        long packedPoint = lParam.ToInt64();
        var point = new NativePoint
        {
            X = unchecked((short)(packedPoint & 0xFFFF)),
            Y = unchecked((short)((packedPoint >> 16) & 0xFFFF))
        };

        if (!ScreenToClient(nativeWindowHandle, ref point))
        {
            Trace.TraceError(
                "Could not convert lyric overlay hit-test coordinates. Win32 error: {0}",
                Marshal.GetLastPInvokeError());
            x = 0;
            y = 0;
            return false;
        }

        uint dpi = OperatingSystem.IsWindowsVersionAtLeast(10, 0, 14393)
            ? GetDpiForWindow(nativeWindowHandle)
            : 96;
        if (dpi == 0)
        {
            Trace.TraceError("GetDpiForWindow returned zero for the lyric overlay.");
            dpi = 96;
        }

        double scale = dpi / 96d;
        x = point.X / scale;
        y = point.Y / scale;
        return true;
    }

    private static nint SetWindowLongPtr(nint hWnd, int index, nint value) =>
        IntPtr.Size == 8
            ? SetWindowLongPtrW(hWnd, index, value)
            : SetWindowLongW(hWnd, index, value);

    private static nint GetWindowLongPtr(nint hWnd, int index) =>
        IntPtr.Size == 8
            ? GetWindowLongPtrW(hWnd, index)
            : GetWindowLongW(hWnd, index);

    private static bool SetWindowPos(nint hWnd) =>
        SetWindowPosNative(
            hWnd,
            0,
            0,
            0,
            0,
            0,
            SwpNoSize | SwpNoMove | SwpNoZOrder | SwpNoActivate | SwpFrameChanged);

    private static void RestoreExtendedStyle(nint hWnd, nint style)
    {
        Marshal.SetLastPInvokeError(0);
        SetWindowLongPtr(hWnd, GwlExStyle, style);
        int error = Marshal.GetLastPInvokeError();
        if (error != 0)
            Trace.TraceError("Could not restore window style. Win32 error: {0}", error);
        else if (!SetWindowPos(hWnd))
            Trace.TraceError(
                "Could not refresh restored lyric overlay style. Win32 error: {0}",
                Marshal.GetLastPInvokeError());
    }

    private sealed class WindowHook(
        Func<double, double, bool>? isClientHitTest,
        WindowProcDelegate windowProc)
    {
        public Func<double, double, bool>? IsClientHitTest { get; set; } = isClientHitTest;
        public WindowProcDelegate WindowProc { get; } = windowProc;
        public nint PreviousWindowProc { get; set; }
        public Dictionary<int, Action> HotKeyCallbacks { get; } = new();
    }

    [UnmanagedFunctionPointer(CallingConvention.Winapi)]
    private delegate nint WindowProcDelegate(
        nint hWnd,
        uint message,
        nint wParam,
        nint lParam);

    [StructLayout(LayoutKind.Sequential)]
    private struct NativePoint
    {
        public int X;
        public int Y;
    }

    [DllImport("user32.dll", EntryPoint = "SetWindowLongPtrW", SetLastError = true)]
    private static extern nint SetWindowLongPtrW(nint hWnd, int index, nint value);

    [DllImport("user32.dll", EntryPoint = "SetWindowLongW", SetLastError = true)]
    private static extern nint SetWindowLongW(nint hWnd, int index, nint value);

    [DllImport("user32.dll", EntryPoint = "GetWindowLongPtrW", SetLastError = true)]
    private static extern nint GetWindowLongPtrW(nint hWnd, int index);

    [DllImport("user32.dll", EntryPoint = "GetWindowLongW", SetLastError = true)]
    private static extern nint GetWindowLongW(nint hWnd, int index);

    [DllImport("user32.dll", EntryPoint = "CallWindowProcW", SetLastError = true)]
    private static extern nint CallWindowProcW(
        nint previousWindowProc,
        nint hWnd,
        uint message,
        nint wParam,
        nint lParam);

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool RegisterHotKey(
        nint hWnd,
        int id,
        uint modifiers,
        uint virtualKey);

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool UnregisterHotKey(nint hWnd, int id);

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool ScreenToClient(nint hWnd, ref NativePoint point);

    [DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(nint hWnd);

    [DllImport("user32.dll", EntryPoint = "SetWindowPos", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetWindowPosNative(
        nint hWnd,
        nint hWndInsertAfter,
        int x,
        int y,
        int width,
        int height,
        uint flags);
}
