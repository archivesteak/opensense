using System.Text.Json;
using OpenSense.App.Services;
using OpenSense.Core.Settings;

namespace OpenSense.Core.Tests;

public sealed class AccentThemeTests
{
    [Fact]
    public void Built_in_presets_expose_five_ordered_themes_defaulting_to_monochrome()
    {
        Assert.Equal(5, AccentThemes.All.Count);
        Assert.Equal("monochrome", AccentThemes.DefaultId);
        Assert.Equal(
            ["monochrome", "crimson", "cyan", "emerald", "violet"],
            AccentThemes.All.Select(p => p.Id));
        Assert.Equal(
            ["Mono", "Crimson", "Cyan", "Emerald", "Violet"],
            AccentThemes.All.Select(p => p.DisplayName));
    }

    [Fact]
    public void Preset_tokens_match_charcoal_dark_design_system()
    {
        var darkInk = new ThemeRgba(0xFF, 0x12, 0x12, 0x15);
        Assert.Equal(new ThemeRgba(0xFF, 0xEC, 0xEC, 0xEF), AccentThemes.Monochrome.Accent);
        Assert.Equal(darkInk, AccentThemes.Monochrome.AccentContrast);
        Assert.Equal(new ThemeRgba(0xFF, 0xF8, 0x71, 0x71), AccentThemes.Crimson.Accent);
        Assert.Equal(darkInk, AccentThemes.Crimson.AccentContrast);
        Assert.Equal(new ThemeRgba(0xFF, 0x38, 0xBD, 0xF8), AccentThemes.Cyan.Accent);
        Assert.Equal(darkInk, AccentThemes.Cyan.AccentContrast);
        Assert.Equal(new ThemeRgba(0xFF, 0x34, 0xD3, 0x99), AccentThemes.Emerald.Accent);
        Assert.Equal(darkInk, AccentThemes.Emerald.AccentContrast);
        Assert.Equal(new ThemeRgba(0xFF, 0xA7, 0x8B, 0xFA), AccentThemes.Violet.Accent);
        Assert.Equal(darkInk, AccentThemes.Violet.AccentContrast);
    }

    [Theory]
    [InlineData(null, "monochrome", 0)]
    [InlineData("", "monochrome", 0)]
    [InlineData("   ", "monochrome", 0)]
    [InlineData("unknown-accent", "monochrome", 0)]
    [InlineData("monochrome", "monochrome", 0)]
    [InlineData("CRIMSON", "crimson", 1)]
    [InlineData("Cyan", "cyan", 2)]
    [InlineData("emerald", "emerald", 3)]
    [InlineData("ViOlEt", "violet", 4)]
    public void Resolve_and_index_handle_case_insensitive_and_fallback_values(string? input, string expectedId, int expectedIndex)
    {
        var resolved = AccentThemes.Resolve(input);
        Assert.Equal(expectedId, resolved.Id);
        Assert.Equal(expectedIndex, AccentThemes.IndexOf(input));
    }

    [Fact]
    public void UiSettings_accent_theme_defaults_to_monochrome_and_round_trips_json()
    {
        var defaults = new UserSettings();
        Assert.Equal(AccentThemes.DefaultId, defaults.Ui.AccentTheme);

        // Existing user.json without AccentTheme deserializes cleanly to monochrome.
        var legacy = JsonSerializer.Deserialize<UserSettings>("""{"Ui":{"Theme":2}}""", SettingsJson.Options);
        Assert.NotNull(legacy);
        Assert.Equal(AccentThemes.DefaultId, legacy.Ui.AccentTheme);
        Assert.Equal(2, legacy.Ui.Theme);

        var updated = defaults with { Ui = defaults.Ui with { AccentTheme = "cyan" } };
        var json = JsonSerializer.Serialize(updated, SettingsJson.Options);
        var loaded = JsonSerializer.Deserialize<UserSettings>(json, SettingsJson.Options);
        Assert.NotNull(loaded);
        Assert.Equal("cyan", loaded.Ui.AccentTheme);
    }
}
