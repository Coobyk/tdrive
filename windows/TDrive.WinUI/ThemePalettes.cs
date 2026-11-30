using Microsoft.UI;

namespace TDrive.WinUI;

public sealed class ThemePalette
{
    public required string Id { get; init; }
    public required string Name { get; init; }
    public required bool IsDark { get; init; }
    public required string Canvas { get; init; }
    public required string Surface0 { get; init; }
    public required string Surface1 { get; init; }
    public required string Surface2 { get; init; }
    public required string Surface3 { get; init; }
    public required string Text { get; init; }
    public required string TextSoft { get; init; }
    public required string TextMuted { get; init; }
    public required string Border { get; init; }
    public required string BorderSoft { get; init; }
    public required string Accent { get; init; }
    public required string AccentHover { get; init; }
    public required string AccentStrong { get; init; }
    public required string OnAccent { get; init; }

    public Windows.UI.Color CanvasColor => Parse(Canvas);
    public Windows.UI.Color Surface1Color => Parse(Surface1);
    public Windows.UI.Color AccentColor => Parse(Accent);
    public Windows.UI.Color TextColor => Parse(Text);

    public static Windows.UI.Color Parse(string hex)
    {
        var value = Convert.ToUInt32(hex.TrimStart('#'), 16);
        return ColorHelper.FromArgb(
            255,
            (byte)((value >> 16) & 0xff),
            (byte)((value >> 8) & 0xff),
            (byte)(value & 0xff));
    }

    public static Windows.UI.Color WithAlpha(Windows.UI.Color color, byte alpha) =>
        ColorHelper.FromArgb(alpha, color.R, color.G, color.B);
}

public static class ThemePalettes
{
    public const string DefaultPaletteId = "tokyo-night";

    // Values are ported from upstream TDrive's theme-palettes.css.
    public static readonly IReadOnlyList<ThemePalette> All =
    [
        new ThemePalette
        {
            Id = "tokyo-night", Name = "Tokyo Night", IsDark = true,
            Canvas = "#1a1b26", Surface0 = "#16161e", Surface1 = "#1f2335", Surface2 = "#24283b", Surface3 = "#2f3650",
            Text = "#f5f7ff", TextSoft = "#c0caf5", TextMuted = "#8b95c5", Border = "#2f3650", BorderSoft = "#292e42",
            Accent = "#7aa2f7", AccentHover = "#8fb4ff", AccentStrong = "#5d85e0", OnAccent = "#16161e"
        },
        new ThemePalette
        {
            Id = "quiet-relay", Name = "Quiet Relay", IsDark = true,
            Canvas = "#0e171c", Surface0 = "#121e24", Surface1 = "#18272f", Surface2 = "#20343d", Surface3 = "#29454f",
            Text = "#e7f0f2", TextSoft = "#c1d0d4", TextMuted = "#94a7ad", Border = "#5a737c", BorderSoft = "#30464f",
            Accent = "#2aabee", AccentHover = "#4bb8ef", AccentStrong = "#168fca", OnAccent = "#0e171c"
        },
        new ThemePalette
        {
            Id = "catppuccin-mocha", Name = "Catppuccin Mocha", IsDark = true,
            Canvas = "#1e1e2e", Surface0 = "#181825", Surface1 = "#242435", Surface2 = "#313244", Surface3 = "#45475a",
            Text = "#f1f3fb", TextSoft = "#cdd6f4", TextMuted = "#a6adc8", Border = "#45475a", BorderSoft = "#313244",
            Accent = "#89b4fa", AccentHover = "#a4c6ff", AccentStrong = "#6ea2f3", OnAccent = "#11111b"
        },
        new ThemePalette
        {
            Id = "dracula", Name = "Dracula", IsDark = true,
            Canvas = "#282a36", Surface0 = "#21222c", Surface1 = "#30323f", Surface2 = "#383a4a", Surface3 = "#44475a",
            Text = "#f8f8f2", TextSoft = "#e7e7f0", TextMuted = "#adb4d3", Border = "#55586f", BorderSoft = "#44475a",
            Accent = "#bd93f9", AccentHover = "#ccaaff", AccentStrong = "#a879ec", OnAccent = "#211a2f"
        },
        new ThemePalette
        {
            Id = "nord", Name = "Nord", IsDark = true,
            Canvas = "#2e3440", Surface0 = "#272c36", Surface1 = "#353c49", Surface2 = "#3b4252", Surface3 = "#4c566a",
            Text = "#eceff4", TextSoft = "#d8dee9", TextMuted = "#adb9ca", Border = "#5c687f", BorderSoft = "#434c5e",
            Accent = "#88c0d0", AccentHover = "#a0d0dc", AccentStrong = "#6daabb", OnAccent = "#202731"
        },
        new ThemePalette
        {
            Id = "graphite", Name = "Graphite", IsDark = true,
            Canvas = "#08090a", Surface0 = "#0f1011", Surface1 = "#141516", Surface2 = "#1a1b1d", Surface3 = "#232427",
            Text = "#f7f8f8", TextSoft = "#d0d6e0", TextMuted = "#8a8f98", Border = "#2e3033", BorderSoft = "#1f2023",
            Accent = "#4ea7f0", AccentHover = "#6db6f3", AccentStrong = "#2f93e0", OnAccent = "#08090a"
        },
        new ThemePalette
        {
            Id = "daybreak", Name = "Daybreak", IsDark = false,
            Canvas = "#eef4f5", Surface0 = "#f8fbfb", Surface1 = "#ffffff", Surface2 = "#e6eef0", Surface3 = "#d8e4e7",
            Text = "#17262c", TextSoft = "#36515a", TextMuted = "#668089", Border = "#a9c0c6", BorderSoft = "#d4e1e4",
            Accent = "#1689be", AccentHover = "#0f79ad", AccentStrong = "#086894", OnAccent = "#ffffff"
        }
    ];

    public static ThemePalette Get(string? id) =>
        All.FirstOrDefault(p => p.Id == id) ?? All[0];
}
