using Microsoft.Extensions.DependencyInjection;
using Microsoft.UI.Xaml.Controls;
using OpenSense.App.Localization;
using OpenSense.App.Services;
using OpenSense.App.ViewModels;

namespace OpenSense.App.Views;

public sealed partial class DashboardPage : Page
{
    public DashboardPage()
    {
        var services = App.Current.Services;
        Monitor = services.GetRequiredService<MonitorViewModel>();
        Fans = services.GetRequiredService<FanControlViewModel>();
        System = services.GetRequiredService<SystemViewModel>();
        Updates = services.GetRequiredService<UpdateNotificationService>();
        InitializeComponent();
        Loaded += (_, _) => SyncCoolingModeSelection();
    }

    private void SyncCoolingModeSelection()
    {
        if (CoolingModeSegmented.SelectedIndex != Fans.ModeIndex)
            CoolingModeSegmented.SelectedIndex = Fans.ModeIndex;
    }

    public MonitorViewModel Monitor { get; }

    public FanControlViewModel Fans { get; }

    public SystemViewModel System { get; }

    public UpdateNotificationService Updates { get; }

    public static int FanRpm(int? rpm) => rpm ?? 0;

    public static double FanBoost(int? boost) => boost ?? double.NaN;

    public static string LoadDetail(string load, string name) => Strings.Format("Dashboard_LoadDetail", load, name);

    public static string GpuDetail(bool asleep, string load, string name) =>
        asleep ? Strings.Format("Dashboard_AsleepDetail", name) : LoadDetail(load, name);

    public static string PowerSource(bool onAc) => Strings.Get(onAc ? "PowerSource_PluggedIn" : "PowerSource_Battery");

    public static int PerformanceColumn(bool cooling) => cooling ? 1 : 0;

    public static int PerformanceSpan(bool cooling) => cooling ? 1 : 2;
}
