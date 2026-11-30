using System.Text.Json;
using Microsoft.UI.Xaml;

namespace TDrive.WinUI;

public partial class App : Application
{
    private Window? _window;

    public App()
    {
        InitializeComponent();
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        var cli = Environment.GetCommandLineArgs();
        for (int i = 1; i < cli.Length; i++)
        {
            if (cli[i].Equals("--setup", StringComparison.OrdinalIgnoreCase) && i + 2 < cli.Length)
            {
                _window = new SetupWindow(isUninstall: false, manifestPath: cli[i + 1], sourceOrInstallDir: cli[i + 2]);
                _window.Activate();
                return;
            }
            if (cli[i].Equals("--uninstall", StringComparison.OrdinalIgnoreCase))
            {
                var dir = i + 1 < cli.Length ? cli[i + 1] : AppContext.BaseDirectory.TrimEnd('\\', '/');
                _window = new SetupWindow(isUninstall: true, manifestPath: null, sourceOrInstallDir: dir);
                _window.Activate();
                return;
            }
        }

        var beginAttempt = false;
        var handshake = NativeCore.UpdateStartupHandshake(AutoUpdater.CurrentVersion());
        if (handshake.Ok && handshake.Json is not null)
        {
            try
            {
                using var doc = JsonDocument.Parse(handshake.Json);
                var action = doc.RootElement.TryGetProperty("action", out var actionEl)
                    ? actionEl.GetString()
                    : null;
                if (action == "RollbackRequired")
                {
                    NativeCore.UpdateLaunchRollback(Environment.ProcessId);
                    return;
                }
                beginAttempt = action == "BeginAttempt";
            }
            catch
            {
            }
        }

        _window = new MainWindow();
        _window.Activate();
        if (beginAttempt)
        {
            _ = MarkUpdateHealthyAfterStartupAsync();
        }
    }

    private static async Task MarkUpdateHealthyAfterStartupAsync()
    {
        try
        {
            await Task.Delay(TimeSpan.FromSeconds(5));
            NativeCore.UpdateMarkSuccess(AutoUpdater.CurrentVersion());
        }
        catch
        {
        }
    }
}
