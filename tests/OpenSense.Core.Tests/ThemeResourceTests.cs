using System.Text.RegularExpressions;
using System.Xml.Linq;

namespace OpenSense.Core.Tests;

/// <summary>
/// Guards every XAML view and style in OpenSense.App against undefined custom {ThemeResource} / {StaticResource}
/// keys (which throw XamlParseException at runtime when navigating to the affected page).
/// </summary>
public sealed partial class ThemeResourceTests
{
    private static readonly XNamespace XamlNs = "http://schemas.microsoft.com/winfx/2006/xaml";
    private static readonly XNamespace WinUiNs = "http://schemas.microsoft.com/winfx/2006/xaml/presentation";

    private static readonly string AppFolder = Path.Combine(SourceTree.Root, "src", "OpenSense.App");
    private static readonly string ThemeFile = Path.Combine(AppFolder, "Themes", "Theme.xaml");

    private static readonly string[] CustomPrefixes =
    [
        "Obsidian", "AppAccent", "Thermal", "Temperature", "Gauge", "Chart", "Zone",
        "Page", "Section", "CardStyle", "Grouped", "Hairline", "Inset", "StatusPill",
        "AccentTag", "Stepper", "ColorButton", "CaptionMuted", "HeroTemp", "FanRpm",
        "BigNumber", "TileValue", "SecondaryText", "AppFont", "AppDisplay",
    ];

    [Fact]
    public void Every_custom_xaml_resource_reference_is_defined()
    {
        var (topLevel, defaultDict, _, _) = LoadThemeKeys();
        var defined = new HashSet<string>(topLevel.Concat(defaultDict), StringComparer.Ordinal);
        var missing = new List<string>();

        foreach (var file in SourceXamlFiles())
        {
            var text = File.ReadAllText(file);
            var localKeys = LocalKeyPattern().Matches(text).Select(m => m.Groups[1].Value).ToHashSet(StringComparer.Ordinal);
            var relative = Path.GetRelativePath(AppFolder, file);

            foreach (Match match in ResourceReferencePattern().Matches(text))
            {
                var key = match.Groups[2].Value;
                if (!IsCustomKey(key))
                    continue;
                if (!defined.Contains(key) && !localKeys.Contains(key))
                    missing.Add($"{relative}: {match.Value}");
            }
        }

        Assert.Empty(missing);
    }

    [Fact]
    public void Theme_dictionaries_define_all_custom_surface_brushes_in_Light_and_HighContrast()
    {
        var (_, defaultDict, lightDict, highContrastDict) = LoadThemeKeys();
        var required = defaultDict
            .Where(k => k.StartsWith("Obsidian", StringComparison.Ordinal)
                     || k.StartsWith("Gauge", StringComparison.Ordinal)
                     || k.StartsWith("Chart", StringComparison.Ordinal)
                     || k.StartsWith("Zone", StringComparison.Ordinal))
            .ToList();

        var missing = new List<string>();
        foreach (var key in required)
        {
            if (!lightDict.Contains(key))
                missing.Add($"Light dictionary missing {key}");
            if (!highContrastDict.Contains(key))
                missing.Add($"HighContrast dictionary missing {key}");
        }

        Assert.Empty(missing);
    }

    private static (HashSet<string> TopLevel, HashSet<string> Default, HashSet<string> Light, HashSet<string> HighContrast) LoadThemeKeys()
    {
        var doc = XDocument.Load(ThemeFile);
        var root = doc.Root!;
        var topLevel = root.Elements()
            .Select(e => e.Attribute(XamlNs + "Key")?.Value)
            .OfType<string>()
            .ToHashSet(StringComparer.Ordinal);

        HashSet<string> ThemeDict(string name) => root
            .Elements(WinUiNs + "ResourceDictionary.ThemeDictionaries")
            .Elements(WinUiNs + "ResourceDictionary")
            .Where(d => string.Equals(d.Attribute(XamlNs + "Key")?.Value, name, StringComparison.Ordinal))
            .Elements()
            .Select(e => e.Attribute(XamlNs + "Key")?.Value)
            .OfType<string>()
            .ToHashSet(StringComparer.Ordinal);

        return (topLevel, ThemeDict("Default"), ThemeDict("Light"), ThemeDict("HighContrast"));
    }

    private static IEnumerable<string> SourceXamlFiles() =>
        Directory.EnumerateFiles(AppFolder, "*.xaml", SearchOption.AllDirectories)
            .Where(f => !f.Contains($"{Path.DirectorySeparatorChar}bin{Path.DirectorySeparatorChar}", StringComparison.OrdinalIgnoreCase)
                     && !f.Contains($"{Path.DirectorySeparatorChar}obj{Path.DirectorySeparatorChar}", StringComparison.OrdinalIgnoreCase));

    private static bool IsCustomKey(string key) =>
        CustomPrefixes.Any(p => key.StartsWith(p, StringComparison.Ordinal));

    [GeneratedRegex(@"\{(ThemeResource|StaticResource)\s+([^\}\s]+)\}")]
    private static partial Regex ResourceReferencePattern();

    [GeneratedRegex(@"x:Key=""([^""]+)""")]
    private static partial Regex LocalKeyPattern();
}
