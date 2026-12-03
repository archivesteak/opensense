using OpenSense.App.Services;
using OpenSense.Core.Control;

namespace OpenSense.Core.Tests;

public sealed class FanModeSelectionTests
{
    [Fact]
    public void Default_mode_index_is_auto()
    {
        Assert.Equal(0, FanModeSelectionPolicy.DefaultModeIndex);
        Assert.Equal(FanControlMode.Auto, (FanControlMode)FanModeSelectionPolicy.DefaultModeIndex);
    }

    [Theory]
    [InlineData(FanControlMode.Auto, 0)]
    [InlineData(FanControlMode.Max, 1)]
    [InlineData(FanControlMode.Custom, 2)]
    [InlineData((FanControlMode)(-1), 0)]
    [InlineData((FanControlMode)99, 0)]
    public void NormalizeMode_falls_back_to_auto_for_invalid_values(FanControlMode input, int expected) =>
        Assert.Equal(expected, FanModeSelectionPolicy.NormalizeMode(input));

    [Theory]
    [InlineData(-1, 0, 0, false)]
    [InlineData(-1, 1, 1, false)]
    [InlineData(-1, -1, 0, false)]
    [InlineData(5, 2, 2, false)]
    [InlineData(0, 2, 0, true)]
    [InlineData(1, 0, 1, true)]
    [InlineData(2, 0, 2, true)]
    public void CoerceModeIndex_rejects_transient_negative_indices_and_preserves_valid_selection(
        int candidate, int lastValid, int expectedIndex, bool expectedAccepted)
    {
        var (index, accepted) = FanModeSelectionPolicy.CoerceModeIndex(candidate, lastValid);
        Assert.Equal(expectedIndex, index);
        Assert.Equal(expectedAccepted, accepted);
    }

    [Theory]
    [InlineData(-1, 0, 0, false)]
    [InlineData(-1, 1, 1, false)]
    [InlineData(3, 1, 1, false)]
    [InlineData(0, 1, 0, true)]
    [InlineData(1, 0, 1, true)]
    public void CoerceKindIndex_ignores_transient_negative_indices(int candidate, int lastValid, int expectedIndex, bool expectedAccepted)
    {
        var (index, accepted) = FanModeSelectionPolicy.CoerceKindIndex(candidate, lastValid);
        Assert.Equal(expectedIndex, index);
        Assert.Equal(expectedAccepted, accepted);
    }

    [Fact]
    public void Template_initialization_with_unchanged_values_does_not_hijack_auto_to_custom()
    {
        Assert.False(FanModeSelectionPolicy.ShouldSwitchToCustom(
            isLoading: false,
            currentMode: FanControlMode.Auto,
            candidatePercent: 30,
            appliedPercent: 30,
            candidateUseCurve: false,
            appliedUseCurve: false));
    }

    [Fact]
    public void Genuine_user_slider_or_kind_change_switches_auto_to_custom()
    {
        Assert.True(FanModeSelectionPolicy.ShouldSwitchToCustom(
            isLoading: false,
            currentMode: FanControlMode.Auto,
            candidatePercent: 60,
            appliedPercent: 30,
            candidateUseCurve: false,
            appliedUseCurve: false));

        Assert.True(FanModeSelectionPolicy.ShouldSwitchToCustom(
            isLoading: false,
            currentMode: FanControlMode.Auto,
            candidatePercent: 30,
            appliedPercent: 30,
            candidateUseCurve: true,
            appliedUseCurve: false));

        // Never switches while loading or already in Custom.
        Assert.False(FanModeSelectionPolicy.ShouldSwitchToCustom(
            isLoading: true,
            currentMode: FanControlMode.Auto,
            candidatePercent: 60,
            appliedPercent: 30,
            candidateUseCurve: false,
            appliedUseCurve: false));
        Assert.False(FanModeSelectionPolicy.ShouldSwitchToCustom(
            isLoading: false,
            currentMode: FanControlMode.Custom,
            candidatePercent: 60,
            appliedPercent: 30,
            candidateUseCurve: false,
            appliedUseCurve: false));
    }
}
