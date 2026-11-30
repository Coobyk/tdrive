using System.Text.Json;
using System.Text.Json.Serialization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;

namespace TDrive.WinUI;

public sealed class ThemePreferenceDto
{
    [JsonPropertyName("palette_id")] public string PaletteId { get; set; } = ThemePalettes.DefaultPaletteId;
}

public sealed partial class MainWindow
{
    private string _activeThemePaletteId = ThemePalettes.DefaultPaletteId;
    private string _savedThemePaletteId = ThemePalettes.DefaultPaletteId;

    private string ThemePreferencePath()
    {
        var root = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "tdrive");
        var account = string.IsNullOrWhiteSpace(_activeAccountId) ? "default" : _activeAccountId!;
        foreach (var ch in Path.GetInvalidFileNameChars()) account = account.Replace(ch, '_');
        return Path.Combine(root, "accounts", account, "theme.json");
    }

    private void LoadThemePreference()
    {
        var paletteId = ThemePalettes.DefaultPaletteId;
        try
        {
            var path = ThemePreferencePath();
            if (File.Exists(path))
            {
                var pref = JsonSerializer.Deserialize<ThemePreferenceDto>(File.ReadAllText(path));
                if (!string.IsNullOrWhiteSpace(pref?.PaletteId)) paletteId = pref.PaletteId;
            }
        }
        catch
        {
        }

        _savedThemePaletteId = paletteId;
        ApplyThemePalette(paletteId);
    }

    private void SaveThemePreference()
    {
        try
        {
            var path = ThemePreferencePath();
            Directory.CreateDirectory(Path.GetDirectoryName(path)!);
            File.WriteAllText(path, JsonSerializer.Serialize(
                new ThemePreferenceDto { PaletteId = _activeThemePaletteId },
                new JsonSerializerOptions { WriteIndented = true }));
            _savedThemePaletteId = _activeThemePaletteId;
        }
        catch (Exception ex)
        {
            ShowInfo("Could not save theme", ex.Message, InfoBarSeverity.Warning);
        }
    }

    private void ApplyThemePalette(string paletteId)
    {
        var palette = ThemePalettes.Get(paletteId);
        _activeThemePaletteId = palette.Id;
        RootGrid.RequestedTheme = palette.IsDark ? ElementTheme.Dark : ElementTheme.Light;

        var canvas = ThemePalette.Parse(palette.Canvas);
        var surface0 = ThemePalette.Parse(palette.Surface0);
        var surface1 = ThemePalette.Parse(palette.Surface1);
        var surface2 = ThemePalette.Parse(palette.Surface2);
        var surface3 = ThemePalette.Parse(palette.Surface3);
        var text = ThemePalette.Parse(palette.Text);
        var textSoft = ThemePalette.Parse(palette.TextSoft);
        var textMuted = ThemePalette.Parse(palette.TextMuted);
        var border = ThemePalette.Parse(palette.Border);
        var borderSoft = ThemePalette.Parse(palette.BorderSoft);
        var accent = ThemePalette.Parse(palette.Accent);
        var accentHover = ThemePalette.Parse(palette.AccentHover);
        var accentStrong = ThemePalette.Parse(palette.AccentStrong);
        var onAccent = ThemePalette.Parse(palette.OnAccent);
        var hoverOverlay = ThemePalette.WithAlpha(text, 14);
        var pressOverlay = ThemePalette.WithAlpha(text, 24);

        RootGrid.Background = new SolidColorBrush(canvas);
        SetThemeBrush("TextFillColorPrimaryBrush", text);
        SetThemeBrush("TextFillColorSecondaryBrush", textSoft);
        SetThemeBrush("TextFillColorTertiaryBrush", textMuted);
        SetThemeBrush("TextFillColorDisabledBrush", ThemePalette.WithAlpha(textMuted, 150));
        SetThemeBrush("AccentTextFillColorPrimaryBrush", accent);
        SetThemeBrush("AccentTextFillColorSecondaryBrush", accentHover);
        SetThemeBrush("AccentTextFillColorTertiaryBrush", accentHover);
        SetThemeBrush("AccentTextFillColorDisabledBrush", ThemePalette.WithAlpha(textMuted, 130));
        SetThemeBrush("AccentFillColorDefaultBrush", accent);
        SetThemeBrush("AccentFillColorSecondaryBrush", accentHover);
        SetThemeBrush("AccentFillColorTertiaryBrush", accentStrong);
        SetThemeBrush("AccentFillColorDisabledBrush", ThemePalette.WithAlpha(textMuted, 100));
        SetThemeBrush("TextOnAccentFillColorPrimaryBrush", onAccent);
        SetThemeBrush("TextOnAccentFillColorSecondaryBrush", ThemePalette.WithAlpha(onAccent, 190));
        SetThemeBrush("TextOnAccentFillColorDisabledBrush", ThemePalette.WithAlpha(onAccent, 120));
        SetThemeBrush("CardBackgroundFillColorDefaultBrush", surface1);
        SetThemeBrush("CardBackgroundFillColorSecondaryBrush", surface2);
        SetThemeBrush("CardBackgroundFillColorTertiaryBrush", surface0);
        SetThemeBrush("CardStrokeColorDefaultBrush", borderSoft);
        SetThemeBrush("CardStrokeColorDefaultSolidBrush", border);
        SetThemeBrush("LayerFillColorDefaultBrush", surface1);
        SetThemeBrush("LayerFillColorAltBrush", surface0);
        SetThemeBrush("DividerStrokeColorDefaultBrush", borderSoft);
        SetThemeBrush("SurfaceStrokeColorDefaultBrush", border);
        SetThemeBrush("SurfaceStrokeColorFlyoutBrush", border);
        SetThemeBrush("ControlFillColorDefaultBrush", surface2);
        SetThemeBrush("ControlFillColorSecondaryBrush", surface3);
        SetThemeBrush("ControlFillColorTertiaryBrush", hoverOverlay);
        SetThemeBrush("ControlFillColorDisabledBrush", ThemePalette.WithAlpha(surface2, 150));
        SetThemeBrush("ControlFillColorTransparentBrush", Windows.UI.Color.FromArgb(0, 0, 0, 0));
        SetThemeBrush("ControlFillColorInputActiveBrush", surface0);
        SetThemeBrush("ControlStrokeColorDefaultBrush", border);
        SetThemeBrush("ControlStrokeColorSecondaryBrush", borderSoft);
        SetThemeBrush("ControlStrongFillColorDefaultBrush", surface3);
        SetThemeBrush("ControlStrongFillColorDisabledBrush", ThemePalette.WithAlpha(surface3, 120));
        SetThemeBrush("ControlSolidFillColorDefaultBrush", surface2);
        SetThemeBrush("SubtleFillColorTransparentBrush", Windows.UI.Color.FromArgb(0, 0, 0, 0));
        SetThemeBrush("SubtleFillColorSecondaryBrush", hoverOverlay);
        SetThemeBrush("SubtleFillColorTertiaryBrush", pressOverlay);
        SetThemeBrush("SubtleFillColorDisabledBrush", Windows.UI.Color.FromArgb(0, 0, 0, 0));
        SetThemeBrush("FocusStrokeColorOuterBrush", accent);
        SetThemeBrush("FocusStrokeColorInnerBrush", onAccent);
        SetThemeBrush("NavigationViewDefaultPaneBackground", surface0);
        SetThemeBrush("NavigationViewExpandedPaneBackground", surface0);
        SetThemeBrush("NavigationViewTopPaneBackground", surface0);

        SetThemeColor("SystemAccentColor", accent);
        SetThemeColor("SystemAccentColorLight1", accentHover);
        SetThemeColor("SystemAccentColorLight2", accentHover);
        SetThemeColor("SystemAccentColorLight3", accentStrong);
        SetThemeColor("SystemAccentColorDark1", accentStrong);
        SetThemeColor("SystemAccentColorDark2", accentStrong);
        SetThemeColor("SystemAccentColorDark3", accentStrong);
        SetThemeColor("SystemColorWindowColor", canvas);
        SetThemeColor("SystemColorWindowTextColor", text);
    }

    private void SetThemeBrush(string key, Windows.UI.Color color)
    {
        var brush = new SolidColorBrush(color);
        RootGrid.Resources[key] = brush;
        Application.Current.Resources[key] = brush;
    }

    private void SetThemeColor(string key, Windows.UI.Color color)
    {
        RootGrid.Resources[key] = color;
        Application.Current.Resources[key] = color;
    }

    private UIElement BuildThemePalettePicker()
    {
        var panel = new StackPanel { Spacing = 7 };
        var cards = new Dictionary<string, Border>();

        void RefreshSelection()
        {
            foreach (var palette in ThemePalettes.All)
            {
                if (!cards.TryGetValue(palette.Id, out var card)) continue;
                var selected = palette.Id == _activeThemePaletteId;
                card.BorderBrush = new SolidColorBrush(selected
                    ? ThemePalette.Parse(palette.Accent)
                    : ThemePalette.Parse(palette.BorderSoft));
                card.BorderThickness = new Thickness(selected ? 2 : 1);
            }
        }

        foreach (var palette in ThemePalettes.All)
        {
            var swatches = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 4, VerticalAlignment = VerticalAlignment.Center };
            foreach (var colorHex in new[] { palette.Canvas, palette.Surface2, palette.Accent, palette.Text })
            {
                swatches.Children.Add(new Border
                {
                    Width = 16,
                    Height = 16,
                    CornerRadius = new CornerRadius(4),
                    Background = new SolidColorBrush(ThemePalette.Parse(colorHex)),
                    BorderBrush = new SolidColorBrush(ThemePalette.Parse(palette.BorderSoft)),
                    BorderThickness = new Thickness(1)
                });
            }

            var textPanel = new StackPanel { Spacing = 1, VerticalAlignment = VerticalAlignment.Center };
            textPanel.Children.Add(new TextBlock
            {
                Text = palette.Name,
                FontWeight = Microsoft.UI.Text.FontWeights.SemiBold,
                Foreground = new SolidColorBrush(ThemePalette.Parse(palette.Text))
            });
            textPanel.Children.Add(new TextBlock
            {
                Text = palette.IsDark ? "Dark palette" : "Light palette",
                FontSize = 11,
                Foreground = new SolidColorBrush(ThemePalette.Parse(palette.TextMuted))
            });

            var row = new Grid { ColumnSpacing = 10 };
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            row.Children.Add(swatches);
            Grid.SetColumn(textPanel, 1);
            row.Children.Add(textPanel);

            var card = new Border
            {
                CornerRadius = new CornerRadius(7),
                Padding = new Thickness(10, 8, 10, 8),
                Background = new SolidColorBrush(ThemePalette.Parse(palette.Surface1)),
                Child = row
            };
            cards[palette.Id] = card;

            var button = new Button
            {
                Content = card,
                Padding = new Thickness(0),
                Background = new SolidColorBrush(Windows.UI.Color.FromArgb(0, 0, 0, 0)),
                BorderThickness = new Thickness(0),
                HorizontalAlignment = HorizontalAlignment.Stretch,
                HorizontalContentAlignment = HorizontalAlignment.Stretch
            };
            var id = palette.Id;
            button.Click += (_, _) =>
            {
                ApplyThemePalette(id);
                RefreshSelection();
            };
            panel.Children.Add(button);
        }

        RefreshSelection();
        return panel;
    }
}
