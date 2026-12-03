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

/// <summary>
/// Pure decision rules for toggling the main window on NitroSense key and global shortcut presses.
/// Kept free of WinUI and Win32 dependencies so unit tests can exercise every transition directly.
/// </summary>
internal static class WindowTogglePolicy
{
    /// <summary>Whether the window is actively on screen (neither hidden in the tray nor minimized).</summary>
    public static bool IsWindowVisibleOnScreen(bool isVisible, bool isMinimized) =>
        isVisible && !isMinimized;

    /// <summary>
    /// Decides whether a key press should bring OpenSense to the front or dismiss it.
    /// Dismisses only when the window is already visible, not minimized, active in the foreground,
    /// and past initial startup; otherwise brings it forward.
    /// </summary>
    public static WindowToggleAction Decide(
        bool isVisible,
        bool isMinimized,
        bool isForeground,
        bool isShellReady,
        bool closeToTray)
    {
        if (!IsWindowVisibleOnScreen(isVisible, isMinimized) || !isForeground || !isShellReady)
            return WindowToggleAction.Show;

        // When CloseToTray is off, minimize instead of quitting so OpenSense.exe keeps listening for the next press.
        return closeToTray ? WindowToggleAction.HideToTray : WindowToggleAction.Minimize;
    }
}
