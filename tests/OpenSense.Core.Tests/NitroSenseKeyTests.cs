using Microsoft.Extensions.Time.Testing;
using OpenSense.App.Services;

namespace OpenSense.Core.Tests;

public class NitroSenseKeyTests
{
    [Fact]
    public void Keyboard_press_fires_once_until_break_even_while_held()
    {
        var time = new FakeTimeProvider();
        using var tracker = new NitroSenseKeyTracker(time);

        Assert.True(tracker.HandleKeyboardInput(NitroSenseKeyTracker.KeyboardScanCode, isExtendedE0: true, isKeyUp: false));
        // Auto-repeat while held stays suppressed even after the debounce window passes.
        time.Advance(TimeSpan.FromSeconds(1));
        Assert.False(tracker.HandleKeyboardInput(NitroSenseKeyTracker.KeyboardScanCode, isExtendedE0: true, isKeyUp: false));
        Assert.False(tracker.HandleKeyboardInput(NitroSenseKeyTracker.KeyboardScanCode, isExtendedE0: true, isKeyUp: true));
        Assert.True(tracker.HandleKeyboardInput(NitroSenseKeyTracker.KeyboardScanCode, isExtendedE0: true, isKeyUp: false));
    }

    [Fact]
    public void Keyboard_and_hid_deduplicate_within_debounce_window_and_allow_fast_second_press()
    {
        var time = new FakeTimeProvider();
        using var tracker = new NitroSenseKeyTracker(time);
        byte[] hidPress = [0x00, 0x81, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00];

        // Single physical press reporting on keyboard E0 75 and vendor HID 81 FF within 100 ms fires once.
        Assert.True(tracker.HandleKeyboardInput(NitroSenseKeyTracker.KeyboardScanCode, isExtendedE0: true, isKeyUp: false));
        time.Advance(TimeSpan.FromMilliseconds(20));
        Assert.False(tracker.HandleHidReports(hidPress, reportSize: hidPress.Length, reportCount: 1));
        Assert.False(tracker.HandleKeyboardInput(NitroSenseKeyTracker.KeyboardScanCode, isExtendedE0: true, isKeyUp: true));

        // Immediate switch bounce inside the debounce window is also suppressed.
        time.Advance(TimeSpan.FromMilliseconds(30));
        Assert.False(tracker.HandleKeyboardInput(NitroSenseKeyTracker.KeyboardScanCode, isExtendedE0: true, isKeyUp: false));
        Assert.False(tracker.HandleKeyboardInput(NitroSenseKeyTracker.KeyboardScanCode, isExtendedE0: true, isKeyUp: true));

        // Once the 100 ms window passes, a fast deliberate second tap (e.g. dismissing a misclick) fires cleanly.
        time.Advance(TimeSpan.FromMilliseconds(60));
        Assert.True(tracker.HandleHidReports(hidPress, reportSize: hidPress.Length, reportCount: 1));

        // Reverse order: HID followed closely by keyboard E0 75 is also deduplicated.
        time.Advance(TimeSpan.FromMilliseconds(25));
        Assert.False(tracker.HandleKeyboardInput(NitroSenseKeyTracker.KeyboardScanCode, isExtendedE0: true, isKeyUp: false));
    }

    [Fact]
    public void Non_matching_hid_report_does_not_start_debounce_window()
    {
        var time = new FakeTimeProvider();
        using var tracker = new NitroSenseKeyTracker(time);
        byte[] otherHid = [0x01, 0x81, 0xFE, 0x00];
        byte[] hidPress = [0x00, 0x81, 0xFF, 0x00];

        Assert.False(tracker.HandleHidReports(otherHid, reportSize: otherHid.Length, reportCount: 1));
        Assert.True(tracker.HandleHidReports(hidPress, reportSize: hidPress.Length, reportCount: 1));
    }

    [Fact]
    public void Keyboard_ignores_other_scan_codes_and_non_extended_keys()
    {
        using var tracker = new NitroSenseKeyTracker();

        Assert.False(tracker.HandleKeyboardInput(NitroSenseKeyTracker.KeyboardScanCode, isExtendedE0: false, isKeyUp: false));
        Assert.False(tracker.HandleKeyboardInput(0x74, isExtendedE0: true, isKeyUp: false));
        Assert.True(tracker.HandleKeyboardInput(NitroSenseKeyTracker.KeyboardScanCode, isExtendedE0: true, isKeyUp: false));
    }

    [Fact]
    public void ResetKeyState_recovers_after_missed_break_event()
    {
        using var tracker = new NitroSenseKeyTracker();

        Assert.True(tracker.HandleKeyboardInput(NitroSenseKeyTracker.KeyboardScanCode, isExtendedE0: true, isKeyUp: false));
        Assert.False(tracker.HandleKeyboardInput(NitroSenseKeyTracker.KeyboardScanCode, isExtendedE0: true, isKeyUp: false));

        tracker.ResetKeyState();

        Assert.True(tracker.HandleKeyboardInput(NitroSenseKeyTracker.KeyboardScanCode, isExtendedE0: true, isKeyUp: false));
    }

    [Fact]
    public void Hid_matches_acer_signature_and_rejects_non_matching_reports()
    {
        byte[] hit = [0x00, 0x81, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00];
        byte[] wrongByte = [0x01, 0x81, 0xFE, 0x00];
        byte[] shiftedOffset = [0x01, 0x00, 0x81, 0xFF];

        Assert.True(NitroSenseKeyTracker.MatchesHidReports(hit, reportSize: hit.Length, reportCount: 1));
        Assert.False(NitroSenseKeyTracker.MatchesHidReports(wrongByte, reportSize: wrongByte.Length, reportCount: 1));
        Assert.False(NitroSenseKeyTracker.MatchesHidReports(shiftedOffset, reportSize: shiftedOffset.Length, reportCount: 1));
    }

    [Fact]
    public void Hid_finds_signature_in_later_batched_report()
    {
        byte[] batched =
        [
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x02, 0x81, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];

        Assert.True(NitroSenseKeyTracker.MatchesHidReports(batched, reportSize: 8, reportCount: 2));
    }

    [Fact]
    public void Hid_handles_short_and_extreme_bounds_without_overflow()
    {
        byte[] tooShort = [0x00, 0x81];
        byte[] validBytes = [0x00, 0x81, 0xFF, 0x00];
        byte[] nonMatching = [0x00, 0x00, 0x00, 0x00];

        Assert.False(NitroSenseKeyTracker.MatchesHidReports(ReadOnlySpan<byte>.Empty, reportSize: 8, reportCount: 1));
        Assert.False(NitroSenseKeyTracker.MatchesHidReports(tooShort, reportSize: 8, reportCount: 1));
        Assert.False(NitroSenseKeyTracker.MatchesHidReports(validBytes, reportSize: 2, reportCount: 1));
        Assert.False(NitroSenseKeyTracker.MatchesHidReports(validBytes, reportSize: 4, reportCount: 0));
        Assert.False(NitroSenseKeyTracker.MatchesHidReports(nonMatching, reportSize: int.MaxValue, reportCount: 4));
    }

    [Fact]
    public void Retry_recovers_after_transient_startup_failure()
    {
        var time = new FakeTimeProvider();
        using var tracker = new NitroSenseKeyTracker(time);
        var attempts = 0;

        void Attempt()
        {
            attempts++;
            if (attempts < 2)
                tracker.ScheduleRetry(Attempt);
            else
                tracker.CancelRetry();
        }

        tracker.Enable();
        Assert.Equal(NitroSenseKeyTracker.DefaultRetryDelays[0], tracker.ScheduleRetry(Attempt));
        Assert.True(tracker.HasPendingRetry);

        time.Advance(TimeSpan.FromMilliseconds(900));
        Assert.Equal(0, attempts);

        time.Advance(TimeSpan.FromMilliseconds(100));
        Assert.Equal(1, attempts);
        Assert.True(tracker.HasPendingRetry);

        time.Advance(NitroSenseKeyTracker.DefaultRetryDelays[1]);
        Assert.Equal(2, attempts);
        Assert.False(tracker.HasPendingRetry);

        time.Advance(TimeSpan.FromMinutes(1));
        Assert.Equal(2, attempts);
    }

    [Fact]
    public void Retry_stops_after_budget_and_resets_for_unlock_recovery()
    {
        var time = new FakeTimeProvider();
        using var tracker = new NitroSenseKeyTracker(time);
        var attempts = 0;

        tracker.Enable();
        foreach (var expectedDelay in NitroSenseKeyTracker.DefaultRetryDelays)
        {
            Assert.Equal(expectedDelay, tracker.ScheduleRetry(() => attempts++));
            time.Advance(expectedDelay);
        }

        Assert.Equal(NitroSenseKeyTracker.DefaultRetryDelays.Count, attempts);
        Assert.Null(tracker.ScheduleRetry(() => attempts++));
        Assert.False(tracker.HasPendingRetry);

        tracker.ResetRetries();
        Assert.Equal(NitroSenseKeyTracker.DefaultRetryDelays[0], tracker.ScheduleRetry(() => attempts++));
    }

    [Fact]
    public void Disable_drops_pending_and_already_queued_retry_callbacks()
    {
        var time = new FakeTimeProvider();
        var queued = new Queue<Action>();
        using var tracker = new NitroSenseKeyTracker(time, dispatch: queued.Enqueue);
        var attempts = 0;

        tracker.Enable();
        Assert.NotNull(tracker.ScheduleRetry(() => attempts++));
        time.Advance(NitroSenseKeyTracker.DefaultRetryDelays[0]);
        Assert.Single(queued);

        tracker.Disable();
        Assert.False(tracker.HasPendingRetry);

        while (queued.TryDequeue(out var work))
            work();

        Assert.Equal(0, attempts);
    }

    [Theory]
    [InlineData(false, false, false, true, true, WindowToggleAction.Show)]
    [InlineData(false, false, true, true, true, WindowToggleAction.Show)]
    [InlineData(true, true, false, true, true, WindowToggleAction.Show)]
    [InlineData(true, true, true, true, true, WindowToggleAction.Show)]
    [InlineData(true, false, false, true, true, WindowToggleAction.Show)]
    [InlineData(true, false, true, false, true, WindowToggleAction.Show)]
    [InlineData(true, false, true, true, true, WindowToggleAction.HideToTray)]
    [InlineData(true, false, true, true, false, WindowToggleAction.Minimize)]
    public void Window_toggle_policy_decides_show_hide_or_minimize(
        bool isVisible, bool isMinimized, bool isForeground, bool isShellReady, bool closeToTray, WindowToggleAction expected)
    {
        Assert.Equal(expected, WindowTogglePolicy.Decide(isVisible, isMinimized, isForeground, isShellReady, closeToTray));
    }

    [Theory]
    [InlineData(false, false, false)]
    [InlineData(false, true, false)]
    [InlineData(true, true, false)]
    [InlineData(true, false, true)]
    public void Window_visibility_treats_minimized_as_off_screen(bool isVisible, bool isMinimized, bool expected)
    {
        Assert.Equal(expected, WindowTogglePolicy.IsWindowVisibleOnScreen(isVisible, isMinimized));
    }

    [Theory]
    [InlineData(true, WindowToggleAction.HideToTray)]
    [InlineData(false, WindowToggleAction.Minimize)]
    public void Toggle_dismisses_when_pinned_topmost_even_if_foreground_focus_was_not_granted(bool closeToTray, WindowToggleAction expected)
    {
        Assert.Equal(expected, WindowTogglePolicy.Decide(
            isVisible: true,
            isMinimized: false,
            isForeground: false,
            isShellReady: true,
            closeToTray: closeToTray,
            isPinnedTopMost: true));
    }

    [Theory]
    [InlineData("Progman", true)]
    [InlineData("WorkerW", true)]
    [InlineData("Shell_TrayWnd", true)]
    [InlineData("Shell_SecondaryTrayWnd", true)]
    [InlineData("NotifyIconOverflowWindow", true)]
    [InlineData("TopLevelWindowForOverflowXamlIsland", true)]
    [InlineData("ApplicationFrameWindow", false)]
    [InlineData("UnrealWindow", false)]
    [InlineData("", false)]
    [InlineData(null, false)]
    public void Shell_window_class_ignores_desktop_wallpaper_and_taskbar(string? className, bool expected)
    {
        Assert.Equal(expected, WindowTogglePolicy.IsShellWindowClass(className));
    }

    [Fact]
    public void Classify_foreground_distinguishes_exclusive_borderless_topmost_shell_and_normal_windows()
    {
        var monitor = new PixelRect(0, 0, 1920, 1080);
        var maximizedWorkArea = new PixelRect(0, 0, 1920, 1040);
        var normalWindow = new PixelRect(200, 100, 1400, 900);

        Assert.Equal(FullscreenKind.None, WindowTogglePolicy.ClassifyForeground(true, false, true, true, monitor, monitor));
        Assert.Equal(FullscreenKind.ExclusiveD3D, WindowTogglePolicy.ClassifyForeground(false, false, true, false, monitor, monitor));
        Assert.Equal(FullscreenKind.BorderlessOrTopMost, WindowTogglePolicy.ClassifyForeground(false, false, false, false, monitor, monitor));
        Assert.Equal(FullscreenKind.BorderlessOrTopMost, WindowTogglePolicy.ClassifyForeground(false, false, false, true, normalWindow, monitor));
        Assert.Equal(FullscreenKind.None, WindowTogglePolicy.ClassifyForeground(false, true, false, false, monitor, monitor));
        Assert.Equal(FullscreenKind.None, WindowTogglePolicy.ClassifyForeground(false, false, false, false, maximizedWorkArea, monitor));
        Assert.Equal(FullscreenKind.None, WindowTogglePolicy.ClassifyForeground(false, false, false, false, normalWindow, monitor));
    }

    [Fact]
    public void Plan_show_follows_active_monitor_only_when_hidden_or_minimized_and_clamps_bounds()
    {
        var largeWindow = new PixelRect(0, 0, 2200, 1400);
        var secondaryWorkArea = new PixelRect(1920, 0, 3840, 1040); // 1920x1040 on Monitor 2

        // Hidden on Monitor 1 while fullscreen on Monitor 2 -> pin topmost & move centered, clamped to Monitor 2.
        var fromTray = WindowTogglePolicy.PlanShow(
            wasVisibleOnScreen: false,
            isOnSameMonitor: false,
            FullscreenKind.BorderlessOrTopMost,
            largeWindow,
            secondaryWorkArea);
        Assert.True(fromTray.PinTopMost);
        Assert.True(fromTray.MoveToTargetMonitor);
        Assert.Equal(secondaryWorkArea, fromTray.TargetBounds);

        // Smaller window restores centered cleanly inside Monitor 2 work area.
        var standardWindow = new PixelRect(100, 100, 1320, 960); // 1220x860
        var centered = WindowTogglePolicy.PlanShow(
            wasVisibleOnScreen: false,
            isOnSameMonitor: false,
            FullscreenKind.ExclusiveD3D,
            standardWindow,
            secondaryWorkArea);
        Assert.True(centered.PinTopMost);
        Assert.True(centered.MoveToTargetMonitor);
        Assert.Equal(new PixelRect(1920 + 350, 90, 1920 + 350 + 1220, 950), centered.TargetBounds);

        // Empty target work area does not attempt a move.
        var emptyMonitor = WindowTogglePolicy.PlanShow(
            wasVisibleOnScreen: false,
            isOnSameMonitor: false,
            FullscreenKind.BorderlessOrTopMost,
            standardWindow,
            default);
        Assert.True(emptyMonitor.PinTopMost);
        Assert.False(emptyMonitor.MoveToTargetMonitor);
        Assert.Null(emptyMonitor.TargetBounds);

        // Already visible on side Monitor 1 while fullscreen on Monitor 2 -> pin topmost, do NOT steal monitor placement (Option 2C).
        var parkedOnSideMonitor = WindowTogglePolicy.PlanShow(
            wasVisibleOnScreen: true,
            isOnSameMonitor: false,
            FullscreenKind.BorderlessOrTopMost,
            standardWindow,
            secondaryWorkArea);
        Assert.True(parkedOnSideMonitor.PinTopMost);
        Assert.False(parkedOnSideMonitor.MoveToTargetMonitor);
        Assert.Null(parkedOnSideMonitor.TargetBounds);

        // Same monitor normal desktop app -> neither pin nor move.
        var sameMonitorNormal = WindowTogglePolicy.PlanShow(
            wasVisibleOnScreen: false,
            isOnSameMonitor: true,
            FullscreenKind.None,
            standardWindow,
            secondaryWorkArea);
        Assert.False(sameMonitorNormal.PinTopMost);
        Assert.False(sameMonitorNormal.MoveToTargetMonitor);
        Assert.Null(sameMonitorNormal.TargetBounds);
    }

    [Fact]
    public void Fullscreen_pin_tracker_ignores_early_transient_deactivate_and_releases_once_activated()
    {
        var time = new FakeTimeProvider();
        var pin = new FullscreenPinTracker(time, TimeSpan.FromMilliseconds(350));

        Assert.False(pin.IsPinned);
        Assert.False(pin.TryReleaseOnDeactivated());

        // Pinned over fullscreen app: transient Deactivated before activation & inside grace window is ignored.
        pin.OnPinnedShow();
        Assert.True(pin.IsPinned);
        time.Advance(TimeSpan.FromMilliseconds(100));
        Assert.False(pin.TryReleaseOnDeactivated());
        Assert.True(pin.IsPinned);

        // Once OpenSense actually activates, clicking back into the fullscreen app immediately releases TopMost.
        pin.OnActivated();
        Assert.True(pin.HasBeenActivatedSincePin);
        Assert.True(pin.TryReleaseOnDeactivated());
        Assert.False(pin.IsPinned);

        // If activation never arrived (e.g. elevated app) and Deactivated arrives after grace period, release cleanly.
        pin.OnPinnedShow();
        time.Advance(TimeSpan.FromMilliseconds(400));
        Assert.True(pin.TryReleaseOnDeactivated());
        Assert.False(pin.IsPinned);

        // Explicit dismiss always releases immediately.
        pin.OnPinnedShow();
        Assert.True(pin.Release());
        Assert.False(pin.IsPinned);
        Assert.False(pin.Release());
    }
}
