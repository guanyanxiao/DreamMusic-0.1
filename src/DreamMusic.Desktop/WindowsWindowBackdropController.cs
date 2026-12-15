using System.Runtime.InteropServices;
using DreamMusic.Core;

namespace DreamMusic.Desktop;

internal sealed class WindowsWindowBackdropController : IWindowBackdropController
{
    private const int DwmaSystemBackdropType = 38;
    private const int DwmSystemBackdropNone = 1;
    private const int DwmSystemBackdropMica = 2;

    public bool TryClearSystemBackdrop(nint nativeWindowHandle)
    {
        if (!OperatingSystem.IsWindowsVersionAtLeast(10, 0, 22621))
            return true;

        int backdropType = DwmSystemBackdropNone;
        return DwmSetWindowAttribute(
            nativeWindowHandle,
            DwmaSystemBackdropType,
            ref backdropType,
            sizeof(int)) == 0;
    }

    public bool TrySetSystemBackdropMica(nint nativeWindowHandle)
    {
        if (!OperatingSystem.IsWindowsVersionAtLeast(10, 0, 22621))
            return true;

        int backdropType = DwmSystemBackdropMica;
        return DwmSetWindowAttribute(
            nativeWindowHandle,
            DwmaSystemBackdropType,
            ref backdropType,
            sizeof(int)) == 0;
    }

    [DllImport("dwmapi.dll", PreserveSig = true)]
    private static extern int DwmSetWindowAttribute(
        nint hwnd,
        int attribute,
        ref int value,
        int valueSize);
}
