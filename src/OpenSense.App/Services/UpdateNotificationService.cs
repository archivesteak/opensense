using System.ComponentModel;
using System.Diagnostics;
using System.Globalization;
using System.Net.Http;
using System.Text.Json;
using CommunityToolkit.Mvvm.ComponentModel;
using CommunityToolkit.Mvvm.Input;
using Microsoft.Extensions.Logging;
using Microsoft.UI.Dispatching;
using Microsoft.Win32;
using OpenSense.App.Localization;
using OpenSense.Core.Updates;

namespace OpenSense.App.Services;

/// <summary>User response to the update confirmation prompt.</summary>
public enum UpdateDecision
{
    /// <summary>Closed without choosing (e.g. Escape); keep the Dashboard notification visible.</summary>
    Dismiss,

    /// <summary>Yes: download, verify SHA-256, and install the new release.</summary>
    Install,

    /// <summary>No: remain on the current version and hide notifications until a newer CI/CD release ships.</summary>
    Decline,
}

/// <summary>
/// Backend update notification service. Runs a lightweight conditional ETag monitor (<see cref="UpdateMonitor"/>)
/// against GitHub Releases (startup + wake + 15-minute conditional checks with 0-byte 304 responses), supports
/// on-demand manual checks from Settings, and surfaces an "Update available" notification for the Dashboard.
/// Clicking it prompts the user Yes/No to update or stay on their current version.
/// </summary>
public sealed partial class UpdateNotificationService : ObservableObject, IDisposable
{
    private readonly GitHubUpdater _updater;
    private readonly SettingsService _settings;
    private readonly ToastService _toasts;
    private readonly DispatcherQueue _dispatcher;
    private readonly ILogger<UpdateNotificationService> _log;
    private readonly UpdateMonitor _monitor;
    private readonly CancellationTokenSource _cts = new();
    private readonly CancellationToken _stopToken;

    private string? _toastedTag;
    private int _started;
    private int _disposed;

    public UpdateNotificationService(
        GitHubUpdater updater,
        SettingsService settings,
        ToastService toasts,
        DispatcherQueue dispatcher,
        ILogger<UpdateNotificationService> log,
        ILogger<UpdateMonitor> monitorLog)
    {
        _updater = updater;
        _settings = settings;
        _toasts = toasts;
        _dispatcher = dispatcher;
        _log = log;
        _stopToken = _cts.Token;
        Kind = UpdateInstaller.DetectKind();
        _monitor = new UpdateMonitor(
            updater,
            Kind,
            () => _settings.Current.Updates.SkippedVersion,
            monitorLog);
        _monitor.UpdateAvailable += OnUpdateAvailable;
    }

    private bool IsDisposed => Volatile.Read(ref _disposed) != 0;

    public InstallKind Kind { get; }

    public Version CurrentVersion => _updater.CurrentVersion;

    public string CurrentVersionText => $"OpenSense {CurrentVersion.ToString(3)}";

    /// <summary>Prompt callback provided by <see cref="MainWindow"/> to ask Yes (update) or No (stay on current version).</summary>
    public Func<AvailableUpdate, Version, InstallKind, Task<UpdateDecision>>? ConfirmUpdate { get; set; }

    [ObservableProperty]
    [NotifyPropertyChangedFor(nameof(HasUpdate), nameof(NotificationTitle), nameof(NotificationSubtitle))]
    [NotifyCanExecuteChangedFor(nameof(PromptUpdateCommand))]
    public partial AvailableUpdate? Available { get; set; }

    [ObservableProperty]
    [NotifyCanExecuteChangedFor(nameof(CheckNowCommand), nameof(PromptUpdateCommand))]
    public partial bool IsChecking { get; set; }

    [ObservableProperty]
    public partial string Status { get; set; } = "";

    [ObservableProperty]
    [NotifyPropertyChangedFor(nameof(NotificationTitle), nameof(NotificationSubtitle))]
    [NotifyCanExecuteChangedFor(nameof(PromptUpdateCommand), nameof(CheckNowCommand))]
    public partial bool IsDownloading { get; set; }

    [ObservableProperty]
    [NotifyPropertyChangedFor(nameof(NotificationTitle))]
    public partial double DownloadProgress { get; set; }

    [ObservableProperty]
    [NotifyPropertyChangedFor(nameof(HasInstallProblem), nameof(NotificationSubtitle))]
    public partial string? InstallProblem { get; set; }

    public bool HasUpdate => Available is not null;

    public bool HasInstallProblem => !string.IsNullOrEmpty(InstallProblem);

    public string NotificationTitle =>
        IsDownloading
            ? Strings.Format("Update_Downloading", DownloadProgress.ToString("P0", CultureInfo.CurrentCulture))
            : Strings.Get("Update_AvailablePill");

    public string NotificationSubtitle =>
        InstallProblem is { Length: > 0 } problem ? problem
        : Available is { } update ? Strings.Format("Update_BannerTitle", update.Version.ToString(3))
        : "";

    /// <summary>Starts the background conditional ETag monitor and wake listener.</summary>
    public void Start()
    {
        if (IsDisposed || Interlocked.Exchange(ref _started, 1) != 0)
            return;
        SystemEvents.PowerModeChanged += OnPowerModeChanged;
        _ = RunBackgroundAsync(() => _monitor.RunAsync(_stopToken));
    }

    private void OnPowerModeChanged(object? sender, PowerModeChangedEventArgs e)
    {
        if (e.Mode == PowerModes.Resume && !IsDisposed)
            _ = RunBackgroundAsync(() => _monitor.CheckOnceAsync(_stopToken));
    }

    private async Task RunBackgroundAsync(Func<Task> work)
    {
        try
        {
            await Task.Run(work, _stopToken).ConfigureAwait(false);
        }
        catch (OperationCanceledException) when (_stopToken.IsCancellationRequested || IsDisposed)
        {
            // Normal shutdown.
        }
        catch (ObjectDisposedException) when (IsDisposed)
        {
            // Normal shutdown while a wake event raced Dispose().
        }
        catch (Exception ex) when (ex is not OutOfMemoryException)
        {
            LogBackgroundWorkerFailed(ex);
        }
    }

    private void RunOnUi(Action action)
    {
        if (IsDisposed)
            return;
        if (_dispatcher.HasThreadAccess)
        {
            action();
            return;
        }
        _dispatcher.TryEnqueue(() =>
        {
            if (!IsDisposed)
                action();
        });
    }

    private void OnUpdateAvailable(AvailableUpdate update)
    {
        RunOnUi(() =>
        {
            Available = update;
            InstallProblem = null;
            Status = Strings.Format("Update_BannerTitle", update.Version.ToString(3));
            if (!App.Current.IsWindowVisible && !string.Equals(_toastedTag, update.Tag, StringComparison.OrdinalIgnoreCase))
            {
                _toastedTag = update.Tag;
                _toasts.Show(
                    Strings.Format("Update_BannerTitle", update.Version.ToString(3)),
                    Strings.Get("Update_OpenToUpdate"),
                    tag: "update",
                    arguments: "update");
            }
        });
    }

    /// <summary>Manually checks GitHub Releases on demand from Settings, bypassing ETag cache and any declined tag.</summary>
    [RelayCommand(CanExecute = nameof(CanCheck))]
    private async Task CheckNowAsync()
    {
        if (IsDisposed)
            return;

        RunOnUi(() =>
        {
            IsChecking = true;
            Status = Strings.Get("Update_Checking");
        });
        try
        {
            var update = await Task.Run(() => _monitor.ForceCheckAsync(_stopToken), _stopToken);
            if (IsDisposed)
                return;

            RunOnUi(() =>
            {
                if (update is not null)
                {
                    if (string.Equals(_settings.Current.Updates.SkippedVersion, update.Tag, StringComparison.OrdinalIgnoreCase))
                        _settings.Update(s => s with { Updates = s.Updates with { SkippedVersion = null } });
                    Available = update;
                    InstallProblem = null;
                    Status = Strings.Format("Update_BannerTitle", update.Version.ToString(3));
                }
                else
                {
                    Available = null;
                    InstallProblem = null;
                    Status = Strings.Get("Update_UpToDate");
                }
            });
        }
        catch (OperationCanceledException ex)
        {
            if (!IsDisposed && !_stopToken.IsCancellationRequested)
            {
                LogManualCheckFailed(ex);
                RunOnUi(() => Status = Strings.Format("Update_CheckFailed", ex.Message));
            }
        }
        catch (ObjectDisposedException) when (IsDisposed)
        {
            // Normal shutdown while manual check was in flight.
        }
        catch (Exception ex) when (ex is HttpRequestException or JsonException or IOException)
        {
            if (!IsDisposed && !_stopToken.IsCancellationRequested)
            {
                LogManualCheckFailed(ex);
                RunOnUi(() => Status = Strings.Format("Update_CheckFailed", ex.Message));
            }
        }
        finally
        {
            RunOnUi(() => IsChecking = false);
        }
    }

    private bool CanCheck() => !IsChecking && !IsDownloading;

    /// <summary>Invoked when the user clicks the "Update available" notification on the Dashboard or Update now in Settings.</summary>
    [RelayCommand(CanExecute = nameof(CanPrompt))]
    private async Task PromptUpdateAsync()
    {
        if (Available is not { } update || IsDownloading || ConfirmUpdate is null)
            return;

        var decision = await ConfirmUpdate(update, CurrentVersion, Kind);
        switch (decision)
        {
            case UpdateDecision.Install:
                await InstallAsync(update);
                break;
            case UpdateDecision.Decline:
                Decline(update);
                break;
        }
    }

    private bool CanPrompt() => Available is not null && !IsDownloading && !IsChecking;

    private void Decline(AvailableUpdate update)
    {
        _settings.Update(s => s with { Updates = s.Updates with { SkippedVersion = update.Tag } });
        _monitor.ClearLatest();
        RunOnUi(() =>
        {
            Available = null;
            InstallProblem = null;
            Status = "";
        });
        LogDeclined(update.Tag);
    }

    private async Task InstallAsync(AvailableUpdate update)
    {
        if (update.Asset is not { } asset)
        {
            Process.Start(new ProcessStartInfo(update.ReleasePage.ToString()) { UseShellExecute = true })?.Dispose();
            return;
        }

        RunOnUi(() =>
        {
            IsDownloading = true;
            DownloadProgress = 0;
            InstallProblem = null;
        });
        try
        {
            var path = Path.Combine(UpdateInstaller.DownloadDirectory, asset.Name);
            var progress = new Progress<double>(p => RunOnUi(() => DownloadProgress = p));
            await _updater.DownloadAsync(asset, path, progress, _stopToken);
            if (IsDisposed)
                return;

            if (Kind == InstallKind.Installer)
            {
                if (!UpdateInstaller.StartSetup(path))
                {
                    RunOnUi(() =>
                    {
                        InstallProblem = Strings.Get("Update_Cancelled");
                        Status = InstallProblem;
                    });
                    return;
                }
            }
            else
            {
                UpdateInstaller.StartPortableUpdate(path);
            }

            LogInstalling(update.Tag, Kind);
            RunOnUi(App.Current.Quit);
        }
        catch (OperationCanceledException ex) when (_stopToken.IsCancellationRequested || IsDisposed)
        {
            _ = ex;
        }
        catch (ObjectDisposedException) when (IsDisposed)
        {
            // Normal shutdown while download was in flight.
        }
        catch (Exception ex) when (ex is HttpRequestException or OperationCanceledException or IOException or UnauthorizedAccessException
                                       or UpdateVerificationException or InvalidDataException or Win32Exception)
        {
            LogInstallFailed(ex);
            var reason = ex is UpdateVerificationException verification
                ? Strings.Get(verification.Failure == VerificationFailure.NoDigest ? "Update_NoDigest" : "Update_DigestMismatch")
                : ex.Message;
            RunOnUi(() =>
            {
                InstallProblem = Strings.Format("Update_Failed", reason);
                Status = InstallProblem;
            });
        }
        finally
        {
            RunOnUi(() => IsDownloading = false);
        }
    }

    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposed, 1) != 0)
            return;
        if (Volatile.Read(ref _started) != 0)
            SystemEvents.PowerModeChanged -= OnPowerModeChanged;
        _monitor.UpdateAvailable -= OnUpdateAvailable;
        _cts.Cancel();
        _monitor.Dispose();
        _cts.Dispose();
    }

    [LoggerMessage(Level = LogLevel.Information, Message = "User declined update {Tag}; staying on current version")]
    private partial void LogDeclined(string tag);

    [LoggerMessage(Level = LogLevel.Information, Message = "Installing {Tag} ({Kind})")]
    private partial void LogInstalling(string tag, InstallKind kind);

    [LoggerMessage(Level = LogLevel.Error, Message = "Update installation failed")]
    private partial void LogInstallFailed(Exception ex);

    [LoggerMessage(Level = LogLevel.Warning, Message = "Manual update check failed")]
    private partial void LogManualCheckFailed(Exception ex);

    [LoggerMessage(Level = LogLevel.Warning, Message = "Background update monitor worker failed")]
    private partial void LogBackgroundWorkerFailed(Exception ex);
}
