using Microsoft.UI.Windowing;
using Windows.Graphics;
using Windows.Win32;
using Windows.Win32.Foundation;
using Windows.Win32.Graphics.Gdi;
using Windows.Win32.UI.Shell;
using Windows.Win32.UI.WindowsAndMessaging;

namespace OpenSense.App.Services;

/// <summary>Snapshot of the active foreground window and monitor inspected right before showing <see cref="MainWindow"/>.</summary>
internal readonly record struct ForegroundSnapshot(
    HWND Window,
    FullscreenKind Kind,
    HMONITOR Monitor,
    PixelRect TargetWorkArea);

/// <summary>
/// Win32 fullscreen detection, multi-monitor placement, topmost pinning, and escalating foreground activation
/// for <see cref="MainWindow"/>. Pure decision rules live in <see cref="WindowTogglePolicy"/>.
/// </summary>
internal static class FullscreenWindowHelper
{
    private static readonly HWND HwndTopMost = new(-1);
    private static readonly HWND HwndNoTopMost = new(-2);

    /// <summary>Inspects the active foreground window (exclusive D3D, borderless/F11, topmost, and its monitor work area).</summary>
    public static ForegroundSnapshot InspectForeground(HWND ownWindow)
    {
        var foreground = PInvoke.GetForegroundWindow();
        var isOwn = foreground == ownWindow;

        var isExclusiveD3D = PInvoke.SHQueryUserNotificationState(out var notificationState).Succeeded
            && notificationState == QUERY_USER_NOTIFICATION_STATE.QUNS_RUNNING_D3D_FULL_SCREEN;

        if (foreground == HWND.Null)
        {
            var kind = isExclusiveD3D ? FullscreenKind.ExclusiveD3D : FullscreenKind.None;
            return new ForegroundSnapshot(HWND.Null, kind, HMONITOR.Null, default);
        }

        var monitor = PInvoke.MonitorFromWindow(foreground, MONITOR_FROM_FLAGS.MONITOR_DEFAULTTONEAREST);
        var (monitorBounds, workArea) = GetMonitorRects(monitor);
        var windowRect = GetWindowRect(foreground);
        var className = GetClassName(foreground);
        var exStyle = (WINDOW_EX_STYLE)PInvoke.GetWindowLong(foreground, WINDOW_LONG_PTR_INDEX.GWL_EXSTYLE);
        var isTopMost = (exStyle & WINDOW_EX_STYLE.WS_EX_TOPMOST) != 0;

        var classified = WindowTogglePolicy.ClassifyForeground(
            isOwnWindow: isOwn,
            isShellWindow: WindowTogglePolicy.IsShellWindowClass(className),
            isExclusiveD3D: isExclusiveD3D,
            isTopMost: isTopMost,
            windowRect: windowRect,
            monitorBounds: monitorBounds);

        return new ForegroundSnapshot(foreground, classified, monitor, workArea);
    }

    /// <summary>
    /// Reads the window's normal (non-minimized) bounds and monitor via <c>GetWindowPlacement</c> so hidden or
    /// minimized windows (whose live rect is <c>-32000,-32000</c>) still report their true size and display.
    /// Note: Win32 returns <c>rcNormalPosition</c> in workspace coordinates, so monitor matching near a seam on
    /// a display with a top- or left-docked taskbar can differ by the taskbar's thickness.
    /// </summary>
    public static unsafe (HMONITOR Monitor, PixelRect NormalBounds) GetNormalPlacement(HWND hwnd)
    {
        var placement = new WINDOWPLACEMENT { length = (uint)sizeof(WINDOWPLACEMENT) };
        if (PInvoke.GetWindowPlacement(hwnd, ref placement))
        {
            var rc = placement.rcNormalPosition;
            var normal = new PixelRect(rc.left, rc.top, rc.right, rc.bottom);
            var monitor = PInvoke.MonitorFromRect(&rc, MONITOR_FROM_FLAGS.MONITOR_DEFAULTTONEAREST);
            return (monitor, normal);
        }

        return (PInvoke.MonitorFromWindow(hwnd, MONITOR_FROM_FLAGS.MONITOR_DEFAULTTONEAREST), GetWindowRect(hwnd));
    }

    public static void MoveAndResize(MainWindow window, PixelRect bounds) =>
        window.AppWindow.MoveAndResize(new RectInt32(bounds.Left, bounds.Top, bounds.Width, bounds.Height));

    /// <summary>
    /// Updates <c>TopMost</c> on both WinUI's presenter and Win32 Z-order without activating or prematurely
    /// showing the window (<c>SWP_NOACTIVATE</c>).
    /// </summary>
    public static void SetTopMost(MainWindow window, HWND hwnd, bool topMost)
    {
        if (window.AppWindow.Presenter is OverlappedPresenter presenter && presenter.IsAlwaysOnTop != topMost)
            presenter.IsAlwaysOnTop = topMost;

        const SET_WINDOW_POS_FLAGS flags = SET_WINDOW_POS_FLAGS.SWP_NOMOVE | SET_WINDOW_POS_FLAGS.SWP_NOSIZE | SET_WINDOW_POS_FLAGS.SWP_NOACTIVATE;
        PInvoke.SetWindowPos(hwnd, topMost ? HwndTopMost : HwndNoTopMost, 0, 0, 0, 0, flags);
    }

    /// <summary>
    /// Escalating foreground activation without synthetic keystrokes:
    /// direct <c>BringWindowToTop</c> + <c>SetForegroundWindow</c> → <c>AttachThreadInput</c> retry →
    /// brief topmost lift (for normal desktop windows) → <c>SwitchToThisWindow</c> fallback (preserving
    /// <c>HWND_TOPMOST</c> when <paramref name="pinTopMost"/> is true).
    /// </summary>
    public static unsafe void BringToForeground(HWND hwnd, HWND previousForeground, bool pinTopMost)
    {
        if (PInvoke.GetForegroundWindow() == hwnd)
            return;

        PInvoke.BringWindowToTop(hwnd);
        if (PInvoke.SetForegroundWindow(hwnd) && PInvoke.GetForegroundWindow() == hwnd)
            return;

        // Retry with input thread attachment for same-integrity fullscreen apps (F11 browsers, borderless games).
        var foreground = PInvoke.GetForegroundWindow();
        if (foreground == HWND.Null)
            foreground = previousForeground;

        var currentThread = PInvoke.GetCurrentThreadId();
        var foregroundThread = foreground == HWND.Null || foreground == hwnd
            ? 0
            : PInvoke.GetWindowThreadProcessId(foreground, null);
        var attached = foregroundThread != 0 && foregroundThread != currentThread
            && PInvoke.AttachThreadInput(foregroundThread, currentThread, true);
        try
        {
            PInvoke.BringWindowToTop(hwnd);
            PInvoke.SetForegroundWindow(hwnd);
            PInvoke.SetActiveWindow(hwnd);
        }
        finally
        {
            if (attached)
                PInvoke.AttachThreadInput(foregroundThread, currentThread, false);
        }

        if (PInvoke.GetForegroundWindow() == hwnd)
            return;

        const SET_WINDOW_POS_FLAGS showFlags = SET_WINDOW_POS_FLAGS.SWP_NOMOVE | SET_WINDOW_POS_FLAGS.SWP_NOSIZE | SET_WINDOW_POS_FLAGS.SWP_SHOWWINDOW;

        // On normal desktop windows where raw input lacked a foreground grant, lift briefly without leaving pinned.
        if (!pinTopMost)
        {
            PInvoke.SetWindowPos(hwnd, HwndTopMost, 0, 0, 0, 0, showFlags);
            PInvoke.SetWindowPos(hwnd, HwndNoTopMost, 0, 0, 0, 0, showFlags);
            PInvoke.SetForegroundWindow(hwnd);
        }

        // Final escalation when foreground focus is still blocked (including legacy D3D Exclusive Fullscreen).
        if (PInvoke.GetForegroundWindow() != hwnd)
        {
            PInvoke.SwitchToThisWindow(hwnd, true);
            PInvoke.SetForegroundWindow(hwnd);
            if (pinTopMost)
                PInvoke.SetWindowPos(hwnd, HwndTopMost, 0, 0, 0, 0, showFlags);
        }
    }

    private static PixelRect GetWindowRect(HWND hwnd) =>
        PInvoke.GetWindowRect(hwnd, out var rc)
            ? new PixelRect(rc.left, rc.top, rc.right, rc.bottom)
            : default;

    private static unsafe (PixelRect Monitor, PixelRect WorkArea) GetMonitorRects(HMONITOR monitor)
    {
        if (monitor == HMONITOR.Null)
            return default;
        var info = new MONITORINFO { cbSize = (uint)sizeof(MONITORINFO) };
        if (!PInvoke.GetMonitorInfo(monitor, ref info))
            return default;
        var m = info.rcMonitor;
        var w = info.rcWork;
        return (new PixelRect(m.left, m.top, m.right, m.bottom), new PixelRect(w.left, w.top, w.right, w.bottom));
    }

    private static unsafe string GetClassName(HWND hwnd)
    {
        var buffer = stackalloc char[128];
        var len = PInvoke.GetClassName(hwnd, buffer, 128);
        return len > 0 ? new string(buffer, 0, len) : string.Empty;
    }
}
