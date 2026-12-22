namespace OpenSense.App.Services;

/// <summary>What pressing the NitroSense key or global shortcut should do to the main window.</summary>
public enum WindowToggleAction
{
    /// <summary>Restore (if minimized), show (if hidden), and bring the window to the foreground.</summary>
    Show,

    /// <summary>Hide the window to the notification area, returning focus to the previous app.</summary>
    HideToTray,

    /// <summary>Minimize the window to the taskbar while keeping the app running so future presses still work.</summary>
    Minimize,
}

/// <summary>How the currently active foreground window is occupying the screen.</summary>
public enum FullscreenKind
{
    /// <summary>Normal desktop window (neither fullscreen nor always-on-top).</summary>
    None,

    /// <summary>Borderless fullscreen game, F11 browser, fullscreen media player, or an always-on-top window.</summary>
    BorderlessOrTopMost,

    /// <summary>Legacy Direct3D exclusive fullscreen session (<c>QUNS_RUNNING_D3D_FULL_SCREEN</c>).</summary>
    ExclusiveD3D,
}

/// <summary>Screen-space rectangle in physical pixels.</summary>
public readonly record struct PixelRect(int Left, int Top, int Right, int Bottom)
{
    public int Width => Math.Max(0, Right - Left);

    public int Height => Math.Max(0, Bottom - Top);

    public bool IsEmpty => Width <= 0 || Height <= 0;
}

/// <summary>Concrete presentation steps to bring the main window reliably in front of the current foreground app.</summary>
public sealed record WindowShowPlan(
    bool PinTopMost,
    bool MoveToTargetMonitor,
    PixelRect? TargetBounds);

/// <summary>
/// Pure decision rules for toggling, pinning over fullscreen apps, and multi-monitor placement of the main window.
/// Kept free of WinUI and Win32 dependencies so unit tests can exercise every transition directly.
/// </summary>
internal static class WindowTogglePolicy
{
    /// <summary>Whether the window is actively on screen (neither hidden in the tray nor minimized).</summary>
    public static bool IsWindowVisibleOnScreen(bool isVisible, bool isMinimized) =>
        isVisible && !isMinimized;

    /// <summary>
    /// Decides whether a key press should bring OpenSense to the front or dismiss it.
    /// Dismisses only when the window is already visible, not minimized, past initial startup, and either active
    /// in the foreground or currently pinned topmost over a fullscreen app; otherwise brings it forward.
    /// </summary>
    public static WindowToggleAction Decide(
        bool isVisible,
        bool isMinimized,
        bool isForeground,
        bool isShellReady,
        bool closeToTray,
        bool isPinnedTopMost = false)
    {
        if (!IsWindowVisibleOnScreen(isVisible, isMinimized) || (!isForeground && !isPinnedTopMost) || !isShellReady)
            return WindowToggleAction.Show;

        // When CloseToTray is off, minimize instead of quitting so OpenSense.exe keeps listening for the next press.
        return closeToTray ? WindowToggleAction.HideToTray : WindowToggleAction.Minimize;
    }

    /// <summary>
    /// Explorer desktop, taskbar, and tray overflow popup window classes that are system chrome rather than user apps
    /// (some carry <c>WS_EX_TOPMOST</c> or cover a full monitor).
    /// </summary>
    public static bool IsShellWindowClass(string? className) =>
        string.Equals(className, "Progman", StringComparison.OrdinalIgnoreCase)
        || string.Equals(className, "WorkerW", StringComparison.OrdinalIgnoreCase)
        || string.Equals(className, "Shell_TrayWnd", StringComparison.OrdinalIgnoreCase)
        || string.Equals(className, "Shell_SecondaryTrayWnd", StringComparison.OrdinalIgnoreCase)
        || string.Equals(className, "NotifyIconOverflowWindow", StringComparison.OrdinalIgnoreCase)
        || string.Equals(className, "TopLevelWindowForOverflowXamlIsland", StringComparison.OrdinalIgnoreCase);

    /// <summary>Whether <paramref name="windowRect"/> spans the full monitor rectangle (borderless / F11 fullscreen).</summary>
    public static bool IsRectCoveringMonitor(PixelRect windowRect, PixelRect monitorBounds) =>
        !windowRect.IsEmpty
        && !monitorBounds.IsEmpty
        && windowRect.Left <= monitorBounds.Left
        && windowRect.Top <= monitorBounds.Top
        && windowRect.Right >= monitorBounds.Right
        && windowRect.Bottom >= monitorBounds.Bottom;

    /// <summary>Classifies the active foreground window to decide whether OpenSense needs fullscreen topmost presentation.</summary>
    public static FullscreenKind ClassifyForeground(
        bool isOwnWindow,
        bool isShellWindow,
        bool isExclusiveD3D,
        bool isTopMost,
        PixelRect windowRect,
        PixelRect monitorBounds)
    {
        if (isOwnWindow)
            return FullscreenKind.None;
        if (isExclusiveD3D)
            return FullscreenKind.ExclusiveD3D;
        if (!isShellWindow && (isTopMost || IsRectCoveringMonitor(windowRect, monitorBounds)))
            return FullscreenKind.BorderlessOrTopMost;
        return FullscreenKind.None;
    }

    /// <summary>Centers a window of <paramref name="currentWindowRect"/>'s size inside <paramref name="targetWorkArea"/>, clamped to fit.</summary>
    public static PixelRect CenterInWorkArea(PixelRect currentWindowRect, PixelRect targetWorkArea)
    {
        var width = currentWindowRect.Width > 0 ? Math.Min(currentWindowRect.Width, targetWorkArea.Width) : targetWorkArea.Width;
        var height = currentWindowRect.Height > 0 ? Math.Min(currentWindowRect.Height, targetWorkArea.Height) : targetWorkArea.Height;
        var left = targetWorkArea.Left + (targetWorkArea.Width - width) / 2;
        var top = targetWorkArea.Top + (targetWorkArea.Height - height) / 2;
        return new PixelRect(left, top, left + width, top + height);
    }

    /// <summary>
    /// Computes how <c>ShowMainWindow</c> should present the window:
    /// <list type="bullet">
    /// <item>Smart Auto-Release (Option 1A): pins topmost whenever summoned over a fullscreen or topmost app.</item>
    /// <item>Multi-Monitor Restore (Option 2C): moves onto the active monitor only when restoring from hidden/minimized;
    /// leaves an already-visible side-monitor window in place.</item>
    /// </list>
    /// </summary>
    public static WindowShowPlan PlanShow(
        bool wasVisibleOnScreen,
        bool isOnSameMonitor,
        FullscreenKind foregroundKind,
        PixelRect currentWindowRect,
        PixelRect targetWorkArea)
    {
        var pinTopMost = foregroundKind != FullscreenKind.None;
        var moveToMonitor = !wasVisibleOnScreen && !isOnSameMonitor && !targetWorkArea.IsEmpty;
        var targetBounds = moveToMonitor ? CenterInWorkArea(currentWindowRect, targetWorkArea) : (PixelRect?)null;
        return new WindowShowPlan(pinTopMost, moveToMonitor, targetBounds);
    }
}

/// <summary>
/// Tracks Smart Auto-Release (Option 1A) topmost state while OpenSense is shown over a fullscreen app.
/// Ignores transient <c>Deactivated</c> events during initial restore/focus transfer before the window has activated,
/// then releases <c>TopMost</c> as soon as the user clicks back into the fullscreen app or dismisses OpenSense.
/// </summary>
internal sealed class FullscreenPinTracker(TimeProvider? timeProvider = null, TimeSpan? deactivateGrace = null)
{
    public static readonly TimeSpan DefaultDeactivateGrace = TimeSpan.FromMilliseconds(350);

    private readonly TimeProvider _time = timeProvider ?? TimeProvider.System;
    private readonly TimeSpan _deactivateGrace = deactivateGrace ?? DefaultDeactivateGrace;
    private long _pinnedAtTimestamp;

    public bool IsPinned { get; private set; }

    public bool HasBeenActivatedSincePin { get; private set; }

    /// <summary>Records that the window was just pinned topmost over a fullscreen or topmost foreground app.</summary>
    public void OnPinnedShow()
    {
        IsPinned = true;
        HasBeenActivatedSincePin = false;
        _pinnedAtTimestamp = _time.GetTimestamp();
    }

    /// <summary>Records that the window received foreground activation while pinned.</summary>
    public void OnActivated()
    {
        if (IsPinned)
            HasBeenActivatedSincePin = true;
    }

    /// <summary>
    /// Returns <c>true</c> and clears <see cref="IsPinned"/> when a genuine focus loss occurs (after activation or
    /// after the initial transition grace window), so clicking back into a fullscreen app drops OpenSense cleanly.
    /// </summary>
    public bool TryReleaseOnDeactivated()
    {
        if (!IsPinned)
            return false;
        if (!HasBeenActivatedSincePin && _time.GetElapsedTime(_pinnedAtTimestamp) < _deactivateGrace)
            return false;
        Release();
        return true;
    }

    /// <summary>Unconditionally releases pinned state (e.g. on HideToTray, Minimize, or window close).</summary>
    public bool Release()
    {
        if (!IsPinned)
            return false;
        IsPinned = false;
        HasBeenActivatedSincePin = false;
        return true;
    }
}
