namespace OpenSense.App.Services;

/// <summary>RGBA colour token kept independent of WinUI so accent presets can be unit tested directly.</summary>
public readonly record struct ThemeRgba(byte A, byte R, byte G, byte B);

/// <summary>One selectable accent preset in the Neutral Charcoal Dark design system.</summary>
public sealed record AccentThemePreset(
    string Id,
    string DisplayName,
    ThemeRgba Accent,
    ThemeRgba AccentHover,
    ThemeRgba AccentSoft,
    ThemeRgba AccentGlow,
    ThemeRgba AccentContrast);

/// <summary>
/// Five dark-mode-calibrated accent presets matching the Minimalist Neutral Charcoal Dark design system.
/// Monochrome ("Mono") is the default on initial load; all five pair with #121215 contrast text.
/// </summary>
public static class AccentThemes
{
    public const string DefaultId = "monochrome";

    public static AccentThemePreset Monochrome { get; } = new(
        "monochrome",
        "Mono",
        Accent: new(0xFF, 0xEC, 0xEC, 0xEF),
        AccentHover: new(0xFF, 0xFF, 0xFF, 0xFF),
        AccentSoft: new(0x1A, 0xEC, 0xEC, 0xEF),
        AccentGlow: new(0x3D, 0xEC, 0xEC, 0xEF),
        AccentContrast: new(0xFF, 0x12, 0x12, 0x15));

    public static AccentThemePreset Crimson { get; } = new(
        "crimson",
        "Crimson",
        Accent: new(0xFF, 0xF8, 0x71, 0x71),
        AccentHover: new(0xFF, 0xFC, 0xA5, 0xA5),
        AccentSoft: new(0x24, 0xF8, 0x71, 0x71),
        AccentGlow: new(0x57, 0xF8, 0x71, 0x71),
        AccentContrast: new(0xFF, 0x12, 0x12, 0x15));

    public static AccentThemePreset Cyan { get; } = new(
        "cyan",
        "Cyan",
        Accent: new(0xFF, 0x38, 0xBD, 0xF8),
        AccentHover: new(0xFF, 0x7D, 0xD3, 0xFC),
        AccentSoft: new(0x24, 0x38, 0xBD, 0xF8),
        AccentGlow: new(0x57, 0x38, 0xBD, 0xF8),
        AccentContrast: new(0xFF, 0x12, 0x12, 0x15));

    public static AccentThemePreset Emerald { get; } = new(
        "emerald",
        "Emerald",
        Accent: new(0xFF, 0x34, 0xD3, 0x99),
        AccentHover: new(0xFF, 0x6E, 0xE7, 0xB7),
        AccentSoft: new(0x24, 0x34, 0xD3, 0x99),
        AccentGlow: new(0x57, 0x34, 0xD3, 0x99),
        AccentContrast: new(0xFF, 0x12, 0x12, 0x15));

    public static AccentThemePreset Violet { get; } = new(
        "violet",
        "Violet",
        Accent: new(0xFF, 0xA7, 0x8B, 0xFA),
        AccentHover: new(0xFF, 0xC4, 0xB5, 0xFD),
        AccentSoft: new(0x26, 0xA7, 0x8B, 0xFA),
        AccentGlow: new(0x59, 0xA7, 0x8B, 0xFA),
        AccentContrast: new(0xFF, 0x12, 0x12, 0x15));

    /// <summary>Ordered presets shown in Settings → Appearance.</summary>
    public static IReadOnlyList<AccentThemePreset> All { get; } =
    [
        Monochrome,
        Crimson,
        Cyan,
        Emerald,
        Violet,
    ];

    /// <summary>Resolves a stored preset id, falling back to <see cref="Monochrome"/> for unknown or null values.</summary>
    public static AccentThemePreset Resolve(string? id)
    {
        if (string.IsNullOrWhiteSpace(id))
            return Monochrome;
        foreach (var preset in All)
        {
            if (string.Equals(preset.Id, id, StringComparison.OrdinalIgnoreCase))
                return preset;
        }
        return Monochrome;
    }

    public static int IndexOf(string? id)
    {
        var preset = Resolve(id);
        for (var i = 0; i < All.Count; i++)
        {
            if (All[i].Id == preset.Id)
                return i;
        }
        return 0;
    }
}
