using OpenSense.Core.Control;

namespace OpenSense.App.Services;

/// <summary>
/// Pure WinUI-free state guards for the Cooling mode selector shared by Dashboard and Fans.
/// Guarantees Cooling defaults to <see cref="FanControlMode.Auto"/> (index 0), rejects transient
/// <c>-1</c> indices emitted by WinUI selection controls during initialization/navigation, and prevents
/// <c>FansPage</c> template materialization from falsely hijacking Auto into Custom.
/// </summary>
public static class FanModeSelectionPolicy
{
    public const int DefaultModeIndex = (int)FanControlMode.Auto;
    public const int ModeCount = 3; // Auto (0), Max (1), Custom (2)
    public const int KindCount = 2; // Fixed (0), Curve (1)

    /// <summary>Normalizes a stored/firmware mode to a valid index, defaulting to <see cref="FanControlMode.Auto"/>.</summary>
    public static int NormalizeMode(FanControlMode mode) =>
        Enum.IsDefined(mode) ? (int)mode : DefaultModeIndex;

    /// <summary>
    /// Resolves a candidate <c>SelectedIndex</c> update from the UI. Valid values (<c>0..2</c>) are accepted;
    /// transient <c>-1</c> or out-of-range values fall back to <paramref name="lastValidIndex"/> (defaulting to Auto).
    /// </summary>
    public static (int Index, bool Accepted) CoerceModeIndex(int candidate, int lastValidIndex)
    {
        if (candidate >= 0 && candidate < ModeCount)
            return (candidate, true);
        var fallback = lastValidIndex >= 0 && lastValidIndex < ModeCount ? lastValidIndex : DefaultModeIndex;
        return (fallback, false);
    }

    /// <summary>Resolves a manual fan kind index (<c>0 = Fixed</c>, <c>1 = Curve</c>), ignoring transient <c>-1</c>.</summary>
    public static (int Index, bool Accepted) CoerceKindIndex(int candidate, int lastValidIndex)
    {
        if (candidate >= 0 && candidate < KindCount)
            return (candidate, true);
        var fallback = lastValidIndex >= 0 && lastValidIndex < KindCount ? lastValidIndex : 0;
        return (fallback, false);
    }

    /// <summary>
    /// Returns <c>true</c> only when a manual fan control genuinely diverged from its applied setting
    /// while not loading — never on WinUI template materialization or <c>-1 → 0</c> selection bounces.
    /// </summary>
    public static bool ShouldSwitchToCustom(
        bool isLoading,
        FanControlMode currentMode,
        int candidatePercent,
        int appliedPercent,
        bool candidateUseCurve,
        bool appliedUseCurve) =>
        !isLoading
        && currentMode != FanControlMode.Custom
        && (candidatePercent != appliedPercent || candidateUseCurve != appliedUseCurve);
}
