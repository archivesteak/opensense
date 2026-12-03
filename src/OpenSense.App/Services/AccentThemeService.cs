using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media;
using Windows.UI;

namespace OpenSense.App.Services;

/// <summary>
/// Applies the selected <see cref="AccentThemePreset"/> live to WinUI brush resources and notifies Win2D controls.
/// Mutating <see cref="SolidColorBrush.Color"/> in place updates bound elements immediately without rebuilding pages.
/// </summary>
public static class AccentThemeService
{
    public static AccentThemePreset Current { get; private set; } = AccentThemes.Monochrome;

    public static Color CurrentAccentColor => ToColor(Current.Accent);

    public static Color CurrentAccentSoftColor => ToColor(Current.AccentSoft);

    public static Color CurrentAccentGlowColor => ToColor(Current.AccentGlow);

    public static Color CurrentAccentContrastColor => ToColor(Current.AccentContrast);

    public static event Action? Changed;

    public static Color ToColor(ThemeRgba rgba) => Color.FromArgb(rgba.A, rgba.R, rgba.G, rgba.B);

    /// <summary>Updates all shared accent brushes in <see cref="Application.Resources"/> and raises <see cref="Changed"/>.</summary>
    public static void Apply(string? presetId) => Apply(AccentThemes.Resolve(presetId));

    public static void Apply(AccentThemePreset preset)
    {
        Current = preset;

        var accent = ToColor(preset.Accent);
        var hover = ToColor(preset.AccentHover);
        var soft = ToColor(preset.AccentSoft);
        var glow = ToColor(preset.AccentGlow);
        var contrast = ToColor(preset.AccentContrast);
        var pressed = Color.FromArgb(0xD8, accent.R, accent.G, accent.B);

        if (Application.Current?.Resources is { } resources)
        {
            // Core Obsidian accent tokens
            SetBrush(resources, "AppAccentBrush", accent);
            SetBrush(resources, "AppAccentHoverBrush", hover);
            SetBrush(resources, "AppAccentSoftBrush", soft);
            SetBrush(resources, "AppAccentGlowBrush", glow);
            SetBrush(resources, "AppAccentContrastBrush", contrast);

            // WinUI built-in lightweight styling keys (buttons, switches, sliders, segmented controls, nav rail)
            SetBrush(resources, "AccentFillColorDefaultBrush", accent);
            SetBrush(resources, "AccentFillColorSecondaryBrush", hover);
            SetBrush(resources, "AccentFillColorTertiaryBrush", pressed);
            SetBrush(resources, "AccentTextFillColorPrimaryBrush", accent);
            SetBrush(resources, "AccentTextFillColorSecondaryBrush", hover);
            SetBrush(resources, "AccentTextFillColorTertiaryBrush", accent);
            SetBrush(resources, "TextOnAccentFillColorPrimaryBrush", contrast);
            SetBrush(resources, "TextOnAccentFillColorSecondaryBrush", contrast);
            SetBrush(resources, "TextOnAccentFillColorSelectedTextBrush", contrast);

            SetBrush(resources, "ToggleSwitchFillOn", accent);
            SetBrush(resources, "ToggleSwitchFillOnPointerOver", hover);
            SetBrush(resources, "ToggleSwitchFillOnPressed", pressed);
            SetBrush(resources, "ToggleSwitchKnobFillOn", contrast);
            SetBrush(resources, "ToggleSwitchKnobFillOnPointerOver", contrast);
            SetBrush(resources, "ToggleSwitchKnobFillOnPressed", contrast);

            SetBrush(resources, "SliderTrackValueFill", accent);
            SetBrush(resources, "SliderTrackValueFillPointerOver", hover);
            SetBrush(resources, "SliderTrackValueFillPressed", pressed);
            SetBrush(resources, "SliderThumbBackground", accent);
            SetBrush(resources, "SliderThumbBackgroundPointerOver", hover);
            SetBrush(resources, "SliderThumbBackgroundPressed", pressed);

            SetBrush(resources, "ProgressBarForeground", accent);
            SetBrush(resources, "NavigationViewSelectionIndicatorForeground", accent);
            SetBrush(resources, "NavigationViewItemBackgroundSelected", soft);
            SetBrush(resources, "NavigationViewItemBackgroundSelectedPointerOver", glow);
            SetBrush(resources, "NavigationViewItemForegroundSelected", accent);
            SetBrush(resources, "NavigationViewItemForegroundSelectedPointerOver", hover);
            SetBrush(resources, "NavigationViewItemIconForegroundSelected", accent);
            SetBrush(resources, "NavigationViewItemIconForegroundSelectedPointerOver", hover);

            SetBrush(resources, "SegmentedItemBackgroundSelected", accent);
            SetBrush(resources, "SegmentedItemBackgroundSelectedPointerOver", hover);
            SetBrush(resources, "SegmentedItemBackgroundSelectedPressed", pressed);
            SetBrush(resources, "SegmentedItemForegroundSelected", contrast);
            SetBrush(resources, "SegmentedItemForegroundSelectedPointerOver", contrast);
            SetBrush(resources, "SegmentedItemForegroundSelectedPressed", contrast);
        }

        Changed?.Invoke();
    }

    private static void SetBrush(ResourceDictionary resources, string key, Color color)
    {
        if (resources.TryGetValue(key, out var existing) && existing is SolidColorBrush brush)
            brush.Color = color;
        else
            resources[key] = new SolidColorBrush(color);

        foreach (var dict in resources.MergedDictionaries)
            UpdateDictionary(dict, key, color);
    }

    private static void UpdateDictionary(ResourceDictionary dict, string key, Color color)
    {
        if (dict.TryGetValue(key, out var existing) && existing is SolidColorBrush brush)
            brush.Color = color;
        foreach (var theme in dict.ThemeDictionaries.Values)
        {
            if (theme is ResourceDictionary themeDict && themeDict.TryGetValue(key, out var themed) && themed is SolidColorBrush themedBrush)
                themedBrush.Color = color;
        }
        foreach (var merged in dict.MergedDictionaries)
            UpdateDictionary(merged, key, color);
    }
}
