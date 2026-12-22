using System.Diagnostics;
using System.Net.Http.Headers;
using System.Reflection;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.Win32;
using OpenSense.App.Services;
using OpenSense.App.Startup;
using OpenSense.App.ViewModels;
using OpenSense.Core.Hardware;
using OpenSense.Core.Settings;
using OpenSense.Core.Updates;
using Serilog;
using Windows.Win32;
using Windows.Win32.Foundation;
using Windows.Win32.Graphics.Gdi;

namespace OpenSense.App;

public partial class App : Application
{
    private readonly LaunchOptions _options;
    private readonly SingleInstance _instance;
    private readonly FullscreenPinTracker _fullscreenPin = new();
    private IHost? _host;
    private MainWindow? _window;
    private bool _exiting;
    private bool _showPending;
    private bool _lastWindowVisible;
    private bool _sessionEndedHooked;

    public App(LaunchOptions options, SingleInstance instance)
    {
        _options = options;
        _instance = instance;
        InitializeComponent();
        UnhandledException += (_, e) => Log.Error(e.Exception, "Unhandled UI exception");
    }

    public static new App Current => (App)Application.Current;

    public IServiceProvider Services => _host?.Services ?? throw new InvalidOperationException("The app has not started yet.");

    public LaunchOptions Options => _options;

    protected override async void OnLaunched(LaunchActivatedEventArgs args)
    {
        _host = BuildHost();
        await _host.StartAsync();
        HookSessionEnded();
        var autostartRefresh = Task.Run(AutostartService.Refresh); // a portable copy's sign-in task follows it when it was moved

        // Start key/shortcut listeners before slow window, tray, and notification COM setup at Windows sign-in.
        var settings = Services.GetRequiredService<SettingsService>().Current;
        AccentThemeService.Apply(settings.Ui.AccentTheme);
        var dispatcher = Services.GetRequiredService<DispatcherQueue>();
        _instance.Activated += () => dispatcher.TryEnqueue(RequestShowMainWindow);
        _instance.ExitRequested += () => dispatcher.TryEnqueue(Quit);

        var nitroSenseKey = Services.GetRequiredService<NitroSenseKey>();
        nitroSenseKey.Pressed += RequestToggleMainWindow;
        if (settings.Ui.OpenWithNitroSenseKey)
            nitroSenseKey.Start();
        var shortcut = Services.GetRequiredService<OpenShortcut>();
        shortcut.Pressed += RequestToggleMainWindow;
        shortcut.Set(settings.Ui.OpenShortcut);

        _window = Services.GetRequiredService<MainWindow>();
        _lastWindowVisible = IsWindowVisible;
        _window.Activated += OnWindowActivated;
        _window.AppWindow.Changed += (_, e) =>
        {
            if (!e.DidVisibilityChange && !e.DidPresenterChange)
                return;
            var visible = IsWindowVisible;
            if (!visible && _fullscreenPin.IsPinned)
                ReleaseFullscreenPin();
            if (visible != _lastWindowVisible)
            {
                _lastWindowVisible = visible;
                WindowVisibilityChanged?.Invoke();
            }
        };
        if (_showPending)
        {
            _showPending = false;
            ShowMainWindow();
        }
        else if (!_options.Autostart)
            _window.Activate();

        Services.GetRequiredService<TrayService>().Initialize();
        Services.GetRequiredService<ToastService>().Initialize();
        Services.GetRequiredService<DisplayRefreshService>().Start();
        Services.GetRequiredService<UpdateNotificationService>().Start();
        await autostartRefresh;
        await Services.GetRequiredService<ShellViewModel>().InitializeAsync();
    }

    private IHost BuildHost()
    {
        var builder = Host.CreateApplicationBuilder(new HostApplicationBuilderSettings { DisableDefaults = true });
        var logDirectory = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "OpenSense", "logs");
        builder.Services.AddSerilog(log => log
            .MinimumLevel.Warning()
            .WriteTo.File(Path.Combine(logDirectory, "opensense-.log"), formatProvider: System.Globalization.CultureInfo.InvariantCulture,
                rollingInterval: RollingInterval.Day, retainedFileCountLimit: 7));

        builder.Services.AddSingleton(_options);
        builder.Services.AddSingleton(DispatcherQueue.GetForCurrentThread());
        builder.Services.AddSingleton(new SettingsStore<UserSettings>(SettingsPaths.User));
        builder.Services.AddSingleton<SettingsService>();
        builder.Services.AddSingleton<DeviceSession>();
        builder.Services.AddSingleton<NotificationService>();
        builder.Services.AddSingleton<TrayService>();
        builder.Services.AddSingleton<ToastService>();
        builder.Services.AddSingleton<NavigationService>();
        builder.Services.AddSingleton<NitroSenseKey>();
        builder.Services.AddSingleton<OpenShortcut>();
        builder.Services.AddSingleton<IDisplayRefreshBackend, WindowsDisplayRefreshBackend>();
        builder.Services.AddSingleton<IPowerSource, SystemPowerSource>();
        builder.Services.AddSingleton<DisplayRefreshController>();
        builder.Services.AddSingleton<DisplayRefreshService>();
        builder.Services.AddSingleton(UpdaterOptions());
        builder.Services.AddHttpClient<GitHubUpdater>(client =>
        {
            // GitHub's REST API requires a User-Agent; pin the API version it answers with.
            client.DefaultRequestHeaders.UserAgent.Add(new ProductInfoHeaderValue("OpenSense", UpdaterOptions().CurrentVersion.ToString(3)));
            client.DefaultRequestHeaders.Accept.Add(new MediaTypeWithQualityHeaderValue("application/vnd.github+json"));
            client.DefaultRequestHeaders.Add("X-GitHub-Api-Version", "2022-11-28");
            client.Timeout = TimeSpan.FromMinutes(10); // the installer is ~80 MB
        });

        builder.Services.AddSingleton<ShellViewModel>();
        builder.Services.AddSingleton<MonitorViewModel>();
        builder.Services.AddSingleton<FanControlViewModel>();
        builder.Services.AddSingleton<LightingViewModel>();
        builder.Services.AddSingleton<SystemViewModel>();
        builder.Services.AddSingleton<BatteryViewModel>();
        builder.Services.AddSingleton<StartupViewModel>();
        builder.Services.AddSingleton<GpuClocksViewModel>();
        builder.Services.AddSingleton<BiosSettingsViewModel>();
        builder.Services.AddSingleton<SettingsViewModel>();
        builder.Services.AddSingleton<UpdateNotificationService>();

        builder.Services.AddSingleton<MainWindow>();
        return builder.Build();
    }

    private void RequestShowMainWindow()
    {
        if (_exiting)
            return;
        if (_window is null)
        {
            _showPending = true;
            return;
        }
        ShowMainWindow();
    }

    private void RequestToggleMainWindow()
    {
        if (_exiting)
            return;
        if (_window is null)
        {
            _showPending = true;
            return;
        }
        ToggleMainWindow();
    }

    /// <summary>
    /// Shows OpenSense when hidden, minimized, or behind another window; hides to tray (or minimizes when
    /// <see cref="UiSettings.CloseToTray"/> is off) when already active in the foreground or pinned topmost
    /// over a fullscreen app.
    /// </summary>
    public void ToggleMainWindow()
    {
        if (_window is null || _exiting)
            return;

        var hwnd = WindowHandle(_window);
        var isForeground = PInvoke.GetForegroundWindow() == hwnd;
        var closeToTray = Services.GetRequiredService<SettingsService>().Current.Ui.CloseToTray;
        var action = WindowTogglePolicy.Decide(
            _window.AppWindow.IsVisible,
            IsWindowMinimized(_window),
            isForeground,
            _window.Shell.IsReady,
            closeToTray,
            isPinnedTopMost: _fullscreenPin.IsPinned);

        switch (action)
        {
            case WindowToggleAction.HideToTray:
                ReleaseFullscreenPin();
                _window.HideToTray();
                break;
            case WindowToggleAction.Minimize:
                ReleaseFullscreenPin();
                if (_window.AppWindow.Presenter is OverlappedPresenter presenter)
                    presenter.Minimize();
                break;
            default:
                ShowMainWindow();
                break;
        }
    }

    private static bool IsWindowMinimized(MainWindow window) =>
        window.AppWindow.Presenter is OverlappedPresenter presenter && presenter.State == OverlappedPresenterState.Minimized;

    public void ShowMainWindow()
    {
        if (_window is null || _exiting)
            return;

        var hwnd = WindowHandle(_window);
        var wasVisibleOnScreen = IsWindowVisible;

        // Inspect the foreground fullscreen app and active monitor BEFORE showing/activating OpenSense.
        var foreground = FullscreenWindowHelper.InspectForeground(hwnd);
        var (ownMonitor, ownNormalBounds) = FullscreenWindowHelper.GetNormalPlacement(hwnd);
        var sameMonitor = foreground.Monitor == HMONITOR.Null || ownMonitor == foreground.Monitor;
        var plan = WindowTogglePolicy.PlanShow(
            wasVisibleOnScreen,
            sameMonitor,
            foreground.Kind,
            ownNormalBounds,
            foreground.TargetWorkArea);

        if (_window.AppWindow.Presenter is OverlappedPresenter presenter && presenter.State == OverlappedPresenterState.Minimized)
            presenter.Restore();

        if (plan.MoveToTargetMonitor && plan.TargetBounds is { } targetBounds)
            FullscreenWindowHelper.MoveAndResize(_window, targetBounds);

        if (plan.PinTopMost)
        {
            _fullscreenPin.OnPinnedShow();
            FullscreenWindowHelper.SetTopMost(_window, hwnd, topMost: true);
        }
        else if (_fullscreenPin.IsPinned)
        {
            ReleaseFullscreenPin();
        }

        _window.AppWindow.Show();
        _window.Activate();
        FullscreenWindowHelper.BringToForeground(hwnd, foreground.Window, plan.PinTopMost);
    }

    private void OnWindowActivated(object sender, WindowActivatedEventArgs args)
    {
        if (args.WindowActivationState == WindowActivationState.Deactivated)
        {
            if (_fullscreenPin.TryReleaseOnDeactivated())
                ApplyUnpinnedTopMost();
            return;
        }

        _fullscreenPin.OnActivated();
    }

    private void ReleaseFullscreenPin()
    {
        if (_fullscreenPin.Release())
            ApplyUnpinnedTopMost();
    }

    private void ApplyUnpinnedTopMost()
    {
        if (_window is null || _exiting)
            return;
        FullscreenWindowHelper.SetTopMost(_window, WindowHandle(_window), topMost: false);
    }

    private static HWND WindowHandle(MainWindow window) =>
        new(WinRT.Interop.WindowNative.GetWindowHandle(window));

    private void HookSessionEnded()
    {
        if (_sessionEndedHooked)
            return;
        SystemEvents.SessionEnded += OnSessionEnded;
        _sessionEndedHooked = true;
    }

    private void UnhookSessionEnded()
    {
        if (!_sessionEndedHooked)
            return;
        SystemEvents.SessionEnded -= OnSessionEnded;
        _sessionEndedHooked = false;
    }

    private void OnSessionEnded(object? sender, SessionEndedEventArgs e)
    {
        if (_exiting || _host is not { } host)
            return;
        try
        {
            host.Services.GetRequiredService<SettingsService>().Flush();
        }
        catch (ObjectDisposedException)
        {
        }
    }

    /// <summary>Retry elevation from the "administrator rights needed" screen (portable copy).</summary>
    public void RelaunchElevated()
    {
        _instance.Dispose(); // let the elevated copy become the running instance
        if (Program.TryRelaunchElevated(_options))
            Quit();
    }

    /// <summary>Quits and opens a new copy on the Settings page, e.g. to show a new language.</summary>
    public void Restart()
    {
        _instance.Dispose(); // let the new copy become the running instance once this one has exited
        var arguments = new LaunchOptions { Page = "settings", WaitForProcess = Environment.ProcessId }.ToArguments();
        // Started directly, not through the shell, so it keeps this copy's rights (a portable copy runs elevated).
        Process.Start(new ProcessStartInfo(Environment.ProcessPath!, arguments) { UseShellExecute = false })?.Dispose();
        Quit();
    }

    public void Quit()
    {
        if (_exiting)
            return;
        _exiting = true;
        UnhookSessionEnded();
        if (_host is { } host)
        {
            // Each part closes whatever the one before did: a hosted engine must still hand the fans back.
            Close(Services.GetRequiredService<UpdateNotificationService>);
            Close(Services.GetRequiredService<DisplayRefreshService>);
            Close(Services.GetRequiredService<NitroSenseKey>);
            Close(Services.GetRequiredService<OpenShortcut>);
            Close(Services.GetRequiredService<ToastService>);
            Close(Services.GetRequiredService<TrayService>);
            Close(Services.GetRequiredService<DeviceSession>); // the service keeps control; a hosted engine hands the fans back
            Close(Services.GetRequiredService<SettingsService>);
            Close(() => host);
        }
        Log.CloseAndFlush();
        Exit();
    }

    private static void Close<T>(Func<T> part) where T : IDisposable
    {
        try
        {
            part().Dispose();
        }
        catch (Exception ex) when (ex is not OutOfMemoryException)
        {
            Log.Error(ex, "Closing {Part} failed", typeof(T).Name);
        }
    }

    public bool IsExiting => _exiting;

    /// <summary>The main window is on screen (neither hidden to the notification area nor minimized).</summary>
    public bool IsWindowVisible => _window is not null
        && WindowTogglePolicy.IsWindowVisibleOnScreen(_window.AppWindow.IsVisible, IsWindowMinimized(_window));

    /// <summary>The main window was shown or hidden (<see cref="IsWindowVisible"/>).</summary>
    public event Action? WindowVisibilityChanged;

    /// <summary>This build's version, and the GitHub repository (from RepositoryUrl in Directory.Build.props) to update from.</summary>
    private static UpdaterOptions UpdaterOptions()
    {
        var assembly = typeof(App).Assembly;
        var version = assembly.GetName().Version ?? new Version(0, 0, 0);
        var repository = assembly.GetCustomAttributes<AssemblyMetadataAttribute>().Single(a => a.Key == "RepositoryUrl").Value!;
        return new UpdaterOptions(new Uri(repository).AbsolutePath.Trim('/'), new Version(version.Major, version.Minor, version.Build));
    }
}
